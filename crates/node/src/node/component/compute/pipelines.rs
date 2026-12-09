//! The leader of a component app drives its pipeline runs: for each running run it decides every
//! pending step whose turn has come and logs the decision (`pipelineStep`). A step's work is
//! ordinary compute runs, which the loop in the parent module places, retries and ends.
//!
//! The loop keeps nothing but caches of immutable data (a pipeline by its hash, a compute
//! component's caps): every round reads the replicated records afresh and proposes only what is
//! still pending, and apply lets the first decision for a step win, so a change of leader mid-run
//! never runs a step twice.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use calimero_app_host as host;
use calimero_log::{Bytes, Group, GroupId, Proposal, WriteError};
use calimero_pipeline::{parse_ref, AllowFailures, Caps, Pipeline, Ref, Step};
use serde_json::{json, Map, Value};
use tracing::{debug, warn};

use super::{locked, Driving};
use crate::app::{AppMachine, Status};
use crate::component::run_scope::RunScopeGrant;
use crate::component::{
    cache_key, run_id, CachedRun, ComponentCmd, CostCap, FanOut, PipelineCancelEntry, PipelineRun,
    PipelineStartEntry, PipelineState, RunCaps, StepDecisionEntry, StepRun, StepStatus,
    StepVerdict, Units, BUDGET_EXHAUSTED, COST_CAP, MAX_CACHED_PER_DECISION, MAX_STEP_RUNS,
};
use crate::error::ApiError;
use crate::node::component::entry_bytes;
use crate::node::{off_workers, Node, ViewAnswer, ViewRequest};
use crate::packages::pipelines::{NO_OWN_COMPUTE, SELF_MODULE};
use crate::system::QueueRoom;
use crate::types::{AppRecord, Caller};

const DEFAULT_PAGE: usize = 20; // pipeline runs a list answers when the caller names no limit
const MAX_PAGE: usize = 100; // the most pipeline runs a list answers
const MAX_CACHED: usize = 64; // pipelines and compute components kept in memory, by hash
const MAX_DECISION_RUNS_BYTES: usize = calimero_log::MAX_ENTRY_BYTES - 128 * 1024; // encoded runs of one decision, leaving room for its envelope and cached hits
const RUN_TOO_LARGE: &str = "RUN_TOO_LARGE"; // the reason of a step with a run too big for one log entry
const ITEMS_UNREADABLE: &str = "ITEMS_UNREADABLE"; // the reason of a step built from an earlier step whose item rows are missing or unreadable
const PIPELINE_UNAVAILABLE: &str = "PIPELINE_UNAVAILABLE"; // the reason of a step whose pipeline definition cannot be found
const SECRET_PARAMS_LABEL: &str = "calimero.pipeline-secret-params.v1"; // derives the key secret params are shown hashed under
const CACHE_ARGS_LABEL: &str = "calimero.pipeline-cache-args.v1"; // derives the key a secret run's step args are hashed under for its cache key

/// The shared-memory state of the loop: what is being driven, and what it has looked up.
#[derive(Default)]
pub(super) struct PipelineCaches {
    pub(super) driving: std::sync::Mutex<HashSet<GroupId>>,
    pipelines: std::sync::Mutex<HashMap<String, Arc<Pipeline>>>,
    caps: std::sync::Mutex<HashMap<String, Arc<BTreeMap<String, Caps>>>>,
    /// The runs of each fan-out the leader started, by app group and pipeline run, so a wave is
    /// cut from them instead of resolving every item again; dropped when the step ends or the
    /// node stops leading.
    builds: std::sync::Mutex<HashMap<(GroupId, String), Builds>>,
}

/// The next runs of a fan-out, the cache hits among them, and whether the cost cap kept runs out.
type NextWave = (Vec<StepRun>, Vec<CachedRun>, bool);

/// The runs a running fan-out will have, by step name.
pub(super) type Builds = HashMap<String, Arc<Vec<StepRun>>>;

fn remember<T>(cache: &std::sync::Mutex<HashMap<String, Arc<T>>>, key: &str, value: Arc<T>) {
    let mut cache = locked(cache);
    if cache.len() >= MAX_CACHED {
        cache.clear();
    }
    let _prev = cache.insert(key.to_owned(), value);
}

/// What the step cache knows, as the leader reads it from the group: a file's content hash and
/// whether a key has an entry whose outputs are all still held.
pub(super) struct CacheView<'a> {
    pub(super) sha: &'a dyn Fn(&str) -> Option<String>,
    pub(super) hit: &'a dyn Fn(&str) -> bool,
    /// The key a run with secret params hashes its step args under (`cache_args_key`).
    pub(super) secrets: &'a [u8; 32],
}

/// The compute methods of each compute component a run uses, by bundle hash.
pub(super) type BundleCaps = BTreeMap<String, Arc<BTreeMap<String, Caps>>>;

/// What each step does now: a pending one starts once its needs succeeded or were skipped, fails
/// upstream when one did not, and a cancelled run ends it; a running fan-out gets its next runs
/// while it has items left. `room` is the runs the app can take, `queue` what the system queue
/// would grant now.
pub(super) fn plan(
    pipeline: &Pipeline,
    run: &PipelineRun,
    caps: &BundleCaps,
    (mut room, queue): (usize, &mut QueueRoom),
    view: &CacheView<'_>,
    builds: &mut Builds,
) -> Vec<(String, StepVerdict)> {
    let mut status: BTreeMap<&str, StepStatus> = run
        .steps
        .iter()
        .map(|(name, step)| (name.as_str(), step.status))
        .collect();
    let mut decided = Vec::new();
    let mut waved: HashSet<&str> = HashSet::new();
    let mut budget = Budget::of(run);
    loop {
        let before = decided.len();
        for (name, step) in &pipeline.steps {
            if run.steps.get(name).map(|s| s.status) == Some(StepStatus::Running)
                && waved.insert(name.as_str())
            {
                let wave = next_wave(
                    (pipeline, run, name, step),
                    (caps, room),
                    view,
                    builds,
                    (&mut budget, &mut *queue),
                );
                match wave {
                    Err(reason) => {
                        let reason = reason.to_owned();
                        decided.push((name.clone(), StepVerdict::Failed { reason }));
                        let _prev = status.insert(name.as_str(), StepStatus::Failed);
                    }
                    Ok(Some((runs, cached, blocked))) => {
                        room -= runs.len();
                        if !runs.is_empty() || !cached.is_empty() {
                            decided.push((name.clone(), StepVerdict::More { runs, cached }));
                        }
                        if blocked {
                            decided.push((name.clone(), cost_capped(run)));
                            let _prev = status.insert(name.as_str(), StepStatus::Failed);
                        }
                    }
                    Ok(None) => {}
                }
                continue;
            }
            if status.get(name.as_str()) != Some(&StepStatus::Pending) {
                continue;
            }
            let needs: Vec<StepStatus> = step
                .needs
                .iter()
                .filter_map(|n| status.get(n.as_str()).copied())
                .collect();
            let broken = needs.iter().any(|s| {
                matches!(
                    s,
                    StepStatus::Failed | StepStatus::UpstreamFailed | StepStatus::Cancelled
                )
            });
            let ready = needs.len() == step.needs.len() && needs.iter().all(|s| s.is_ok());
            let mut capped = false;
            let verdict = if run.cancel_requested || run.stopping {
                Some(StepVerdict::Cancelled)
            } else if broken {
                Some(StepVerdict::UpstreamFailed)
            } else if ready {
                match build_step(pipeline, run, name, step, caps, view) {
                    Err(reason) => Some(StepVerdict::Failed {
                        reason: reason.to_owned(),
                    }),
                    Ok(Built::Skip) => Some(StepVerdict::Skipped),
                    Ok(Built::Runs { runs, fan }) => {
                        let all = Arc::new(runs);
                        let wave = wave_size(step, 0, all.len(), room);
                        let (runs, cached, blocked) =
                            admit((&all, 0, true), wave, view, (&mut budget, &mut *queue));
                        capped = blocked;
                        match (runs.is_empty() && cached.is_empty(), blocked) {
                            (true, true) => Some(cost_capped(run)),
                            (true, false) => None,
                            (false, _) => {
                                room -= runs.len();
                                if step.for_each.is_some() {
                                    let _prev = builds.insert(name.clone(), all);
                                }
                                Some(StepVerdict::Start { runs, fan, cached })
                            }
                        }
                    }
                }
            } else {
                None
            };
            let Some(verdict) = verdict else { continue };
            let after = match &verdict {
                StepVerdict::Start { .. } | StepVerdict::More { .. } => StepStatus::Running,
                StepVerdict::Skipped => StepStatus::Skipped,
                StepVerdict::UpstreamFailed => StepStatus::UpstreamFailed,
                StepVerdict::Cancelled => StepStatus::Cancelled,
                StepVerdict::Failed { .. } => StepStatus::Failed,
            };
            let _prev = status.insert(name.as_str(), after);
            decided.push((name.clone(), verdict));
            if capped && after == StepStatus::Running {
                decided.push((name.clone(), cost_capped(run)));
                let _prev = status.insert(name.as_str(), StepStatus::Failed);
            }
        }
        if decided.len() == before {
            return decided;
        }
    }
}

/// What a receipt is built from: run `r`'s record and the proof of each run it started; with
/// `evidence`, each proof's job evidence and the attestation of each job key they name.
fn receipt_source(m: &AppMachine, r: crate::component::PipelineRun, evidence: bool) -> Value {
    let mut proofs = BTreeMap::new();
    let mut jobs = BTreeMap::new();
    for id in r.steps.values().flat_map(|s| &s.runs) {
        let Some(mut proof) = m.step_proof(id) else {
            continue;
        };
        if evidence {
            proof.job = m.job_evidence(id);
            if let Some(key) = proof.job_key.clone().filter(|k| !jobs.contains_key(k)) {
                if let Some(doc) = m.job_attestation(&r.id, &key) {
                    let _prev = jobs.insert(key, doc);
                }
            }
        }
        let _prev = proofs.insert(id.clone(), proof);
    }
    let source = crate::api::pipeline_receipt::ReceiptSource {
        run: r,
        proofs,
        jobs,
    };
    serde_json::to_value(source).unwrap_or(Value::Null)
}

/// The step is stopped because the run's budget (or, for an earlier run, its cost cap) cannot
/// start its next run.
fn cost_capped(run: &PipelineRun) -> StepVerdict {
    let reason = if run.usage.is_some() {
        BUDGET_EXHAUSTED
    } else {
        COST_CAP
    };
    StepVerdict::Failed {
        reason: reason.to_owned(),
    }
}

/// What a run may still start under its budget or, for a run that has a cost cap, under that: the
/// committed cost, or the usage left, counting what this round already decided.
struct Budget {
    cap: Option<CostCap>,
    committed: u128,
    left: Option<Units>,
    /// Whether jobs of the run hold part of the budget, so it comes back as they end.
    holding: bool,
}

impl Budget {
    fn of(run: &PipelineRun) -> Self {
        Self {
            cap: run.cost,
            committed: run.committed_cost(),
            left: run.usage_left(),
            holding: run.usage_held != Units::default(),
        }
    }

    /// How many runs with `caps` can start: under a cost cap, those whose worst cases fit; under a
    /// usage budget, those granted something of both fuel and wall time (the last may get less
    /// than its caps).
    fn afford(&self, caps: RunCaps) -> usize {
        if let Some(left) = self.left {
            let fuel = left.fuel.div_ceil(caps.fuel.max(1));
            let wall = (left.wall_ms / 1000).div_ceil(u64::from(caps.wall_secs.max(1)));
            return usize::try_from(fuel.min(wall)).unwrap_or(usize::MAX);
        }
        let Some(cap) = &self.cap else {
            return usize::MAX;
        };
        let unit = u128::from(cap.unit(caps));
        let left = u128::from(cap.max_cost).saturating_sub(self.committed);
        left.checked_div(unit)
            .map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX))
    }

    /// Whether the budget keeps out runs the wave carries, so the step stops: under a usage
    /// budget, only when nothing is left and no running job will give any back.
    fn blocks(&self, fits: usize, wave: usize) -> bool {
        if self.left.is_some() {
            fits == 0 && !self.holding
        } else {
            fits < wave
        }
    }

    /// Takes `runs` out of the budget; under a usage budget each is cut to what is left.
    fn spend(&mut self, runs: &mut [StepRun]) {
        if let Some(left) = &mut self.left {
            for run in runs.iter_mut() {
                let secs = u32::try_from(left.wall_ms / 1000).unwrap_or(u32::MAX);
                run.caps.fuel = run.caps.fuel.min(left.fuel);
                run.caps.wall_secs = run.caps.wall_secs.min(secs);
                *left = left.minus(Units::of(run.caps));
                self.holding = true;
            }
        } else if let (Some(cap), Some(first)) = (&self.cap, runs.first()) {
            self.committed += u128::from(cap.unit(first.caps)) * runs.len() as u128;
        }
    }
}

/// [`take_wave`] held to what the queue would grant now (at least one run for an `idle` step, so a
/// step never waits on its own runs) and to what the budget affords; the last value says the cap
/// kept runs out that the wave would otherwise have carried, so the step stops here.
fn admit(
    (runs, from, idle): (&[StepRun], usize, bool),
    wave: usize,
    view: &CacheView<'_>,
    (budget, queue): (&mut Budget, &mut QueueRoom),
) -> (Vec<StepRun>, Vec<CachedRun>, bool) {
    let Some(first) = runs.first() else {
        return (Vec::new(), Vec::new(), false);
    };
    let (caps, pool) = (first.caps, first.pool.as_deref());
    let granted = queue.fits(caps.fuel, caps.memory_mib, pool);
    let wave = wave.min(granted.max(usize::from(idle)));
    let fits = budget.afford(caps);
    let (mut fresh, hits) = take_wave(runs, from, wave.min(fits), view);
    let blocked =
        budget.blocks(fits, wave) && take_wave(runs, from, wave, view).0.len() > fresh.len();
    budget.spend(&mut fresh);
    queue.take(caps.fuel, caps.memory_mib, pool, fresh.len());
    (fresh, hits, blocked)
}

/// Runs of a step to start now: `maxParallel` less those active, the app's room and the most a
/// decision may carry, never more than are `left`.
fn wave_size(step: &Step, active: usize, left: usize, room: usize) -> usize {
    let parallel = step
        .max_parallel
        .map_or(usize::MAX, |m| m as usize)
        .saturating_sub(active);
    left.min(parallel).min(room).min(MAX_STEP_RUNS)
}

/// The encoded size of a run inside a decision, comma included.
fn encoded_len(run: &StepRun) -> usize {
    serde_json::to_vec(run).map_or(0, |b| b.len() + 1)
}

/// The runs of a step from index `from` on: each run the cache answers goes into the second list,
/// and at most `wave` others into the first, which ends the wave where it would pass that or
/// where their encoding would pass [`MAX_DECISION_RUNS_BYTES`].
fn take_wave(
    runs: &[StepRun],
    from: usize,
    wave: usize,
    view: &CacheView<'_>,
) -> (Vec<StepRun>, Vec<CachedRun>) {
    let (mut fresh, mut hits) = (Vec::new(), Vec::new());
    let mut bytes = 0;
    for (index, run) in runs.iter().enumerate().skip(from) {
        match run.cache_key.as_ref().filter(|k| (view.hit)(k)) {
            Some(key) if hits.len() < MAX_CACHED_PER_DECISION => hits.push(CachedRun {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                key: key.clone(),
            }),
            Some(_) => break,
            None if fresh.len() < wave && bytes + encoded_len(run) <= MAX_DECISION_RUNS_BYTES => {
                bytes += encoded_len(run);
                fresh.push(run.clone());
            }
            None => break,
        }
    }
    (fresh, hits)
}

/// The next runs of a running fan-out, if it has items left, tolerates its failures so far and
/// the run is not being stopped.
/// A fan-out that cannot be built again (an earlier step's rows are unreadable) answers its stable
/// reason, which fails the step.
fn next_wave(
    (pipeline, run, name, step): (&Pipeline, &PipelineRun, &str, &Step),
    (caps, room): (&BundleCaps, usize),
    view: &CacheView<'_>,
    builds: &mut Builds,
    limits: (&mut Budget, &mut QueueRoom),
) -> Result<Option<NextWave>, &'static str> {
    let Some(state) = run.steps.get(name) else {
        return Ok(None);
    };
    let started = state.started as usize;
    let total = state.fan.total as usize;
    let stopped = run.cancel_requested
        || run.stopping
        || state.capped
        || state.failed_items > state.fan.allowed;
    if stopped || started >= total || step.for_each.is_none() {
        return Ok(None);
    }
    let active = started.saturating_sub(state.finished as usize);
    let wave = wave_size(step, active, total - started, room);
    let runs = match builds.get(name) {
        Some(runs) => Arc::clone(runs),
        None => match build_step(pipeline, run, name, step, caps, view)? {
            Built::Runs { runs, .. } => {
                let runs = Arc::new(runs);
                let _prev = builds.insert(name.to_owned(), Arc::clone(&runs));
                runs
            }
            Built::Skip => return Ok(None),
        },
    };
    let (fresh, hits, blocked) = admit((&runs, started, active == 0), wave, view, limits);
    Ok((!fresh.is_empty() || !hits.is_empty() || blocked).then_some((fresh, hits, blocked)))
}

/// The compute component a step runs in: the run's own for `self`, else the one the run pinned
/// for the module's name.
fn bundle_of<'a>(
    pipeline: &Pipeline,
    run: &'a PipelineRun,
    step: &Step,
) -> Result<&'a str, &'static str> {
    match step.module.as_deref().or(pipeline.module.as_deref()) {
        None | Some(SELF_MODULE) if run.compute_bundle == NO_OWN_COMPUTE => Err("UNKNOWN_MODULE"),
        None | Some(SELF_MODULE) => Ok(&run.compute_bundle),
        Some(name) => run
            .modules
            .get(name)
            .map(String::as_str)
            .ok_or("UNKNOWN_MODULE"),
    }
}

/// What building a step gave: no items to run, or every run it will have.
enum Built {
    Skip,
    Runs { runs: Vec<StepRun>, fan: FanOut },
}

/// What a fan-out runs over: the files of an input or of a step's outputs, or a step's results.
enum Items {
    Files(Vec<String>),
    Values(Vec<Value>),
}

impl Items {
    fn len(&self) -> usize {
        match self {
            Self::Files(f) => f.len(),
            Self::Values(v) => v.len(),
        }
    }
}

/// The files and results a step's `forEach` names, read from the record.
fn items_of(run: &PipelineRun, source: &str) -> Result<Items, &'static str> {
    match parse_ref(source) {
        Some(Ref::Input(n)) => Ok(Items::Files(run.inputs.get(n).cloned().unwrap_or_default())),
        Some(Ref::Step(s, "outputs")) => step_outputs(run, s).map(Items::Files),
        Some(Ref::Step(s, "results")) => step_results(run, s).map(Items::Values),
        _ => Err("BAD_REF"),
    }
}

fn step_outputs(run: &PipelineRun, step: &str) -> Result<Vec<String>, &'static str> {
    match run.steps.get(step) {
        Some(s) if s.items_unreadable => Err(ITEMS_UNREADABLE),
        Some(s) => Ok(s.outputs().map(|o| o.id.clone()).collect()),
        None => Ok(Vec::new()),
    }
}

/// A step's results as JSON, in item order; none are kept once they passed their bound.
fn step_results(run: &PipelineRun, step: &str) -> Result<Vec<Value>, &'static str> {
    let state = run.steps.get(step).ok_or("BAD_REF")?;
    if state.items_unreadable {
        return Err(ITEMS_UNREADABLE);
    }
    if state.results_too_large {
        return Err("RESULTS_TOO_LARGE");
    }
    state
        .run_results
        .values()
        .map(|b| serde_json::from_slice(&b.0).map_err(|_| "BAD_RESULT"))
        .collect()
}

/// The files of a run: the step's `inputs` references in the order written, with `lead` where
/// `item` stands in them, or first when none does. A file is named once.
fn ordered_inputs(
    step: &Step,
    run: &PipelineRun,
    lead: &[String],
) -> Result<Vec<String>, &'static str> {
    let item_placed = step
        .inputs
        .iter()
        .any(|r| matches!(parse_ref(r), Some(Ref::Item)));
    let mut seen: HashSet<String> = HashSet::new();
    let mut inputs: Vec<String> = Vec::new();
    let mut add = |ids: &[String]| {
        for id in ids {
            if seen.insert(id.clone()) {
                inputs.push(id.clone());
            }
        }
    };
    if !item_placed {
        add(lead);
    }
    for reference in &step.inputs {
        match parse_ref(reference) {
            Some(Ref::Item) => add(lead),
            Some(Ref::Input(n)) => add(run.inputs.get(n).map_or(&[][..], Vec::as_slice)),
            Some(Ref::Step(s, "outputs")) => add(&step_outputs(run, s)?),
            _ => return Err("BAD_REF"),
        }
    }
    if inputs.len() > host::MAX_PIPELINE_RUN_INPUTS {
        return Err("TOO_MANY_INPUTS");
    }
    Ok(inputs)
}

/// Every compute run a step will have: one for a plain step, one per batch of items for a
/// `forEach`, one over all a fan-out's outputs for a `collect`. A refusal is a stable code that
/// fails the step.
fn build_step(
    pipeline: &Pipeline,
    run: &PipelineRun,
    name: &str,
    step: &Step,
    caps: &BundleCaps,
    view: &CacheView<'_>,
) -> Result<Built, &'static str> {
    let bundle = bundle_of(pipeline, run, step)?;
    let cap = caps
        .get(bundle)
        .and_then(|methods| methods.get(&step.method))
        .ok_or("UNKNOWN_METHOD")?;
    let limits = step
        .limits
        .unwrap_or_default()
        .overridden_by(run.limits.get(name).copied().unwrap_or_default());
    let caps = RunCaps {
        fuel: limits.fuel.map_or(cap.fuel, |v| v.min(cap.fuel)),
        memory_mib: limits
            .memory_mib
            .map_or(cap.memory_mib, |v| v.min(cap.memory_mib)),
        wall_secs: limits
            .wall_secs
            .map_or(cap.wall_secs, |v| v.min(cap.wall_secs)),
    };
    let make = |index: usize, inputs: Vec<String>, item: Option<&Value>| {
        let args = resolve_args(pipeline, run, step, item)?;
        let key = step
            .cache
            .then(|| step_key(bundle, run, step, &args, &inputs, view))
            .flatten();
        let built = StepRun {
            run: run_id(&run.id, name, index),
            method: step.method.clone(),
            args: Bytes(args),
            inputs,
            caps,
            compute_bundle: (bundle != run.compute_bundle).then(|| bundle.to_owned()),
            cache_key: key,
            pool: step.pool.clone(),
        };
        if encoded_len(&built) > MAX_DECISION_RUNS_BYTES {
            return Err(RUN_TOO_LARGE);
        }
        Ok::<_, &'static str>(built)
    };
    if let Some(source) = &step.for_each {
        let items = items_of(run, source)?;
        let n = items.len();
        if n == 0 {
            return Ok(Built::Skip);
        }
        if n > step.max_items.unwrap_or(u32::MAX) as usize {
            return Err("TOO_MANY_ITEMS");
        }
        let batch = step.batch.unwrap_or(1).max(1) as usize;
        let mut runs = Vec::new();
        for index in 0..n.div_ceil(batch) {
            let range = index * batch..((index + 1) * batch).min(n);
            let (files, item) = match &items {
                Items::Files(f) => {
                    let group = &f[range];
                    (
                        group.to_vec(),
                        group_value(group.iter().map(|id| json!(id))),
                    )
                }
                Items::Values(v) => (Vec::new(), group_value(v[range].iter().cloned())),
            };
            let inputs = ordered_inputs(step, run, &files)?;
            runs.push(make(index, inputs, Some(&item))?);
        }
        let n = u32::try_from(n).map_err(|_| "TOO_MANY_ITEMS")?;
        let allowed = match step.allow_failures {
            None => 0,
            Some(AllowFailures::Count(c)) => c.min(n),
            Some(AllowFailures::Percent(p)) => {
                u32::try_from(u64::from(n) * u64::from(p) / 100).unwrap_or(n)
            }
        };
        let fan = FanOut {
            total: u32::try_from(runs.len()).map_err(|_| "TOO_MANY_ITEMS")?,
            items: n,
            batch: u32::try_from(batch).unwrap_or(u32::MAX),
            allowed,
        };
        return Ok(Built::Runs { runs, fan });
    }
    let lead = match step.collect.as_deref().and_then(parse_ref) {
        Some(Ref::Step(target, "outputs")) => step_outputs(run, target)?,
        _ => Vec::new(),
    };
    let inputs = ordered_inputs(step, run, &lead)?;
    let runs = vec![make(0, inputs, None)?];
    Ok(Built::Runs {
        runs,
        fan: FanOut::SINGLE,
    })
}

/// The step cache key of a run, none when an input's content is not known. A run with secret
/// params keys its args first: the key is shown, and a plain hash of them would test a guess.
fn step_key(
    bundle: &str,
    run: &PipelineRun,
    step: &Step,
    args: &[u8],
    inputs: &[String],
    view: &CacheView<'_>,
) -> Option<String> {
    let hashes: Vec<String> = inputs
        .iter()
        .map(|i| (view.sha)(i))
        .collect::<Option<_>>()?;
    let keyed;
    let args = if run.secret_params.is_empty() {
        args
    } else {
        keyed = crate::backup::tag(view.secrets, args);
        &keyed[..]
    };
    cache_key(bundle, &step.method, args, &hashes)
}

/// The key a secret param's shown hash is made under: derived from K_c, which never leaves the
/// cluster's nodes, so a guess cannot be tested offline.
pub(crate) fn secret_params_key(cluster_key: &[u8; 32]) -> [u8; 32] {
    crate::backup::tag(cluster_key, SECRET_PARAMS_LABEL)
}

fn cache_args_key(cluster_key: &[u8; 32]) -> [u8; 32] {
    crate::backup::tag(cluster_key, CACHE_ARGS_LABEL)
}

/// A run's params as shown: a secret one as `{ hmacSha256 }` over the app, run, name and value,
/// so equal values in two runs do not match.
pub(crate) fn shown_params(
    run: &PipelineRun,
    app: &str,
    key: &[u8; 32],
) -> BTreeMap<String, Value> {
    run.params
        .iter()
        .map(|(name, v)| {
            let shown = if run.secret_params.contains(name) {
                let message = format!("{app}\n{}\n{name}\n{v}", run.id);
                json!({ "hmacSha256": hex::encode(crate::backup::tag(key, message)) })
            } else {
                v.clone()
            };
            (name.clone(), shown)
        })
        .collect()
}

/// A batch's `item`: the value itself for a batch of one, else the list of them.
fn group_value(values: impl Iterator<Item = Value>) -> Value {
    let mut all: Vec<Value> = values.collect();
    if all.len() == 1 {
        all.remove(0)
    } else {
        Value::Array(all)
    }
}

/// A step's `args` with references filled in, as bytes: none is no bytes, as `compute::start`
/// sends for `()`.
fn resolve_args(
    pipeline: &Pipeline,
    run: &PipelineRun,
    step: &Step,
    item: Option<&Value>,
) -> Result<Vec<u8>, &'static str> {
    let args = step
        .args
        .iter()
        .map(|(k, v)| Ok((k.clone(), resolve(pipeline, run, v, item)?)))
        .collect::<Result<Map<String, Value>, &'static str>>()?;
    if args.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = serde_json::to_vec(&args).map_err(|_| "BAD_REF")?;
    if bytes.len() > host::MAX_COMPUTE_ARGS_BYTES {
        return Err("ARGS_TOO_LARGE");
    }
    Ok(bytes)
}

/// `v` with each reference replaced: a param by the run's value or the param's default, the
/// batch's `item`, a step's `result` or `results` by those read as JSON.
fn resolve(
    pipeline: &Pipeline,
    run: &PipelineRun,
    v: &Value,
    item: Option<&Value>,
) -> Result<Value, &'static str> {
    match v {
        Value::String(s) => match parse_ref(s) {
            None => Ok(v.clone()),
            Some(Ref::Param(n)) => run
                .params
                .get(n)
                .cloned()
                .or_else(|| pipeline.params.get(n).and_then(|p| p.default.clone()))
                .ok_or("BAD_REF"),
            Some(Ref::Item) => item.cloned().ok_or("BAD_REF"),
            Some(Ref::Step(step, "result")) => {
                let state = run.steps.get(step).ok_or("NO_RESULT")?;
                if state.items_unreadable {
                    return Err(ITEMS_UNREADABLE);
                }
                if state.results_too_large {
                    return Err("RESULTS_TOO_LARGE");
                }
                let result = state.result().ok_or("NO_RESULT")?;
                serde_json::from_slice(&result.0).map_err(|_| "BAD_RESULT")
            }
            Some(Ref::Step(step, "results")) => step_results(run, step).map(Value::Array),
            Some(_) => Err("BAD_REF"),
        },
        Value::Array(items) => items
            .iter()
            .map(|x| resolve(pipeline, run, x, item))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(map) => map
            .iter()
            .map(|(k, x)| Ok((k.clone(), resolve(pipeline, run, x, item)?)))
            .collect::<Result<Map<_, _>, _>>()
            .map(Value::Object),
        _ => Ok(v.clone()),
    }
}

/// The files a run took in or made, by id.
fn run_file_ids(run: &PipelineRun) -> Vec<String> {
    let taken = run
        .inputs
        .values()
        .flatten()
        .chain(run.input_files.values().map(|f| &f.id));
    let made = run.steps.values().flat_map(|s| s.outputs().map(|o| &o.id));
    taken.chain(made).cloned().collect()
}

/// Whether `step`'s results stay in the run: the run names its final steps and its `outputs`
/// do not name the step.
fn hides_results(run: &PipelineRun, step: &str) -> bool {
    run.final_steps.as_ref().is_some_and(|f| !f.contains(step))
}

/// A pipeline run as the API shows it: sizes, hashes and results only to those who may list
/// the app's files, a result as JSON when it is. Without `items` a step shows counters only: no
/// `runs`, `outputs`, `result` or `results`.
fn run_json(run: &PipelineRun, files: bool, items: bool, hide: Option<(&str, &[u8; 32])>) -> Value {
    let mut v = serde_json::to_value(run).unwrap_or(Value::Null);
    // The key's hash is the node's lookup, not part of the run a reader sees.
    let _key = v.as_object_mut().and_then(|o| o.remove("key"));
    let _counted = v.as_object_mut().and_then(|o| o.remove("finalFiles"));
    if let Some((app, key)) = hide {
        v["params"] = json!(shown_params(run, app, key));
    }
    if let Some(cap) = &run.cost {
        v["cost"]["maxCost"] = json!(cap.max_cost.to_string());
        v["cost"]["worstCase"] = json!(cap.worst_case.to_string());
        v["costSoFar"] = json!(run.cost_so_far.to_string());
    }
    let _held = v.as_object_mut().and_then(|o| o.remove("usageHeld"));
    if let Some(cap) = &run.usage {
        v["usage"] =
            json!({ "maxUsage": cap.max_usage.view(), "worstCase": cap.worst_case.view() });
        v["usageSoFar"] = run.usage_so_far.view();
    }
    if let (false, Some(held)) = (
        files,
        v.get_mut("inputFiles").and_then(Value::as_object_mut),
    ) {
        for f in held.values_mut().filter_map(Value::as_object_mut) {
            let _gone = (f.remove("size"), f.remove("sha256"));
        }
    }
    for (name, step) in &run.steps {
        let Some(shown) = v["steps"][name].as_object_mut() else {
            continue;
        };
        let _gone = (shown.remove("runOutputs"), shown.remove("runResults"));
        let _gone = shown.remove("runCost");
        let _gone = (shown.remove("started"), shown.remove("resultsBytes"));
        if run.cost.is_some() {
            let _prev = shown.insert("cost".to_owned(), json!(step.cost.to_string()));
        }
        let _prev = shown.insert("cached".to_owned(), json!(step.is_cached()));
        let _prev = shown.insert("cachedItems".to_owned(), json!(step.cached_items));
        if !items {
            continue;
        }
        let _prev = shown.insert("runs".to_owned(), json!(step.runs));
        let outputs: Vec<Value> = step
            .outputs()
            .map(|o| {
                let mut o = serde_json::to_value(o).unwrap_or(Value::Null);
                if let (false, Some(o)) = (files, o.as_object_mut()) {
                    let _gone = (o.remove("size"), o.remove("sha256"));
                }
                o
            })
            .collect();
        let _prev = shown.insert("outputs".to_owned(), Value::Array(outputs));
        let json_of =
            |b: &Bytes| serde_json::from_slice(&b.0).unwrap_or_else(|_| json!(hex::encode(&b.0)));
        // A step the run does not hand out keeps its results to itself, as its files.
        let files = files && !hides_results(run, name);
        let result = step.result().filter(|_| files).map(json_of);
        let _prev = shown.insert("result".to_owned(), result.unwrap_or(Value::Null));
        let results: Vec<Value> = step.run_results.values().map(json_of).collect();
        let results = if files {
            Value::Array(results)
        } else {
            Value::Null
        };
        let _prev = shown.insert("results".to_owned(), results);
    }
    v
}

/// The steps whose outputs or results the pending steps and the running fan-outs of `run` that
/// are not built yet refer to: the only item rows a round of planning needs.
fn steps_named(pipeline: &Pipeline, run: &PipelineRun, builds: &Builds) -> BTreeSet<String> {
    fn walk<'a>(v: &'a Value, out: &mut BTreeSet<&'a str>) {
        match v {
            Value::String(s) => note(s, out),
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    fn note<'a>(reference: &'a str, out: &mut BTreeSet<&'a str>) {
        if let Some(Ref::Step(step, _)) = parse_ref(reference) {
            let _new = out.insert(step);
        }
    }
    let mut named = BTreeSet::new();
    for (name, step) in &pipeline.steps {
        let open = match run.steps.get(name) {
            Some(s) => {
                s.status == StepStatus::Pending
                    || (s.status == StepStatus::Running
                        && s.started < s.fan.total
                        && !builds.contains_key(name))
            }
            None => false,
        };
        if !open {
            continue;
        }
        let refs = step
            .for_each
            .iter()
            .chain(&step.collect)
            .chain(&step.inputs);
        refs.for_each(|r| note(r, &mut named));
        step.args.values().for_each(|v| walk(v, &mut named));
    }
    named.into_iter().map(str::to_owned).collect()
}

impl Node {
    /// The reserved view of a pipeline run's record, or of a page of them.
    pub(in crate::node) fn pipeline_view(
        &self,
        g: &Group<AppMachine>,
        req: &ViewRequest,
    ) -> Result<ViewAnswer, ApiError> {
        let files = req.args["files"].as_bool().unwrap_or(false);
        let items = req.args["items"].as_bool().unwrap_or(true);
        // Only the node's own retry and key check ask for secret values: clients cannot name this view.
        let key = secret_params_key(self.cluster_key());
        let hide =
            (req.args["secrets"].as_bool() != Some(true)).then_some((req.app_id.as_str(), &key));
        let limit = match req.args.get("limit").filter(|l| !l.is_null()) {
            None => DEFAULT_PAGE,
            Some(l) => l
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=MAX_PAGE).contains(n))
                .ok_or_else(|| {
                    ApiError::bad_request("BAD_LIMIT", &format!("limit is 1 to {MAX_PAGE}"))
                })?,
        };
        let (result, applied) = g.read_local(|m, applied| {
            let keyed = req.args["key"].as_str().map(|key| {
                m.keyed_pipeline(key)
                    .and_then(|run| m.pipeline_head(&run))
                    .map_or(Value::Null, |r| run_json(&r, files, false, hide))
            });
            let result = keyed.unwrap_or_else(|| match req.args["run"].as_str() {
                Some(run) if req.args["receipt"].as_bool() == Some(true) => {
                    m.pipeline_run(run).map_or(Value::Null, |r| {
                        receipt_source(m, r, req.args["evidence"].as_bool() == Some(true))
                    })
                }
                Some(run) => {
                    let found = if items {
                        m.pipeline_run(run)
                    } else {
                        m.pipeline_head(run)
                    };
                    found.map_or(Value::Null, |r| run_json(&r, files, items, hide))
                }
                None => {
                    // A pipeline key lists its pipelines' runs: filtered before the limit.
                    let named = req.args["pipelines"].as_array();
                    #[cfg(feature = "testing")]
                    let named =
                        named.filter(|_| !crate::testing::lists_every_run(&self.config.public_url));
                    let of_named = |r: &&PipelineRun| {
                        named.is_none_or(|n| n.iter().any(|p| *p == r.pipeline.as_str()))
                    };
                    let ids = req.args["fileIds"].as_bool() == Some(true);
                    #[cfg(feature = "testing")]
                    let ids = ids && !crate::testing::ignores_file_ids(&self.config.public_url);
                    if ids {
                        let files: BTreeSet<String> = m
                            .pipeline_runs_page(usize::MAX)
                            .iter()
                            .filter(of_named)
                            .filter_map(|r| m.pipeline_run(&r.id))
                            .flat_map(|r| run_file_ids(&r))
                            .collect();
                        return json!({ "files": files });
                    }
                    json!({
                        "runs": m
                            .pipeline_runs_page(named.map_or(limit, |_| usize::MAX))
                            .iter()
                            .filter(of_named)
                            .take(limit)
                            .map(|r| run_json(r, files, false, hide))
                            .collect::<Vec<_>>(),
                    })
                }
            });
            (result, applied)
        });
        Ok(ViewAnswer {
            index: applied,
            status: Status::Ok,
            result,
            error: Value::Null,
            timeout: false,
            stream: Vec::new(),
            opened: Vec::new(),
        })
    }

    /// One round of pipeline driving, for each component app group this node leads, unless the
    /// previous round for that app is still running.
    pub fn drive_pipelines(self: &Arc<Self>) {
        for (group, g) in self.led_component_groups() {
            if !locked(&self.compute.pipelines.driving).insert(group) {
                continue;
            }
            let node = Arc::clone(self);
            drop(tokio::spawn(async move {
                let _driving = Driving {
                    groups: &node.compute.pipelines.driving,
                    group,
                };
                node.drive_app_pipelines(group, &g).await;
            }));
        }
    }

    async fn drive_app_pipelines(&self, group: GroupId, g: &Group<AppMachine>) {
        let active = if g.status().is_leader {
            g.read_local(|m, _| m.active_pipelines())
        } else {
            Vec::new()
        };
        locked(&self.compute.pipelines.builds)
            .retain(|(gid, run), _| *gid != group || active.contains(run));
        for id in active {
            let running = g
                .read_local(|m, _| m.pipeline_head(&id))
                .filter(|r| r.state == PipelineState::Running);
            if let Some(run) = running {
                self.drive_pipeline(group, g, &run).await;
            }
        }
    }

    async fn drive_pipeline(&self, group: GroupId, g: &Group<AppMachine>, run: &PipelineRun) {
        let waiting = |s: &crate::component::StepState| match s.status {
            StepStatus::Pending => true,
            StepStatus::Running => s.started < s.fan.total,
            _ => false,
        };
        if !run.steps.values().any(waiting) {
            return;
        }
        let pipeline = match self.pipeline_by_hash(&run.hash).await {
            Ok(pipeline) => pipeline,
            Err(e) if e.status == 404 => {
                debug!(run = %run.id, error = %e.message, "pipeline is gone");
                self.fail_unavailable(g, run).await;
                return;
            }
            Err(e) => {
                debug!(run = %run.id, error = %e.message, "pipeline not loaded");
                return;
            }
        };
        let mut caps = BundleCaps::new();
        let own = Some(&run.compute_bundle).filter(|b| **b != NO_OWN_COMPUTE);
        for bundle in own.into_iter().chain(run.modules.values()) {
            match self.caps_of_component(bundle).await {
                Ok(c) => {
                    let _prev = caps.insert(bundle.clone(), c);
                }
                Err(e) => {
                    debug!(run = %run.id, error = %e.message, "compute component not loaded");
                    return;
                }
            }
        }
        let Some(mut queue) = self.queue_room(g) else {
            return;
        };
        let key = (group, run.id.clone());
        let mut builds = locked(&self.compute.pipelines.builds)
            .remove(&key)
            .unwrap_or_default();
        let wanted = steps_named(&pipeline, run, &builds);
        let secrets = cache_args_key(self.cluster_key());
        let decided = g.read_local(|m, _| {
            let mut run = run.clone();
            m.fill_steps(&mut run, |n| wanted.contains(n));
            let run = &run;
            let room = host::MAX_ACTIVE_RUNS.saturating_sub(m.active_runs().len());
            let view = CacheView {
                sha: &|id| m.file_sha256(id),
                hit: &|key| m.cache_hit(key),
                secrets: &secrets,
            };
            plan(
                &pipeline,
                run,
                &caps,
                (room, &mut queue),
                &view,
                &mut builds,
            )
        });
        builds.retain(|name, _| {
            let open = |s: &crate::component::StepState| {
                s.status == StepStatus::Running && s.started < s.fan.total
            };
            run.steps.get(name).is_some_and(open) || decided.iter().any(|(n, _)| n == name)
        });
        let _prev = locked(&self.compute.pipelines.builds).insert(key, builds);
        for (step, verdict) in decided {
            self.propose_step(g, &run.id, &step, verdict).await;
        }
    }

    /// What the system queue would grant the app's payer now, each of the app's runs not queued yet
    /// taken from the pool it goes to. Read once, outside the app read: a sizing hint, never applied.
    fn queue_room(&self, g: &Group<AppMachine>) -> Option<QueueRoom> {
        let (app_id, active) = g.read_local(|m, _| {
            let records = m.active_runs().into_iter().filter_map(|r| m.run_record(&r));
            let active: Vec<_> = records.map(|r| (r.run, r.caps, r.pool)).collect();
            (m.app_id.clone(), active)
        });
        self.sys(|s| {
            let mut queue = s.queue_room(&crate::usage::payer(s.apps.records.get(&app_id)?));
            for (_, caps, pool) in active
                .iter()
                .filter(|(r, ..)| s.run_slot(&app_id, r).is_none())
            {
                queue.take(caps.fuel, caps.memory_mib, pool.as_deref(), 1);
            }
            Some(queue)
        })
    }

    /// The pipeline's definition is gone: every step that has not started, and every fan-out that
    /// has runs left to start, fails, which ends the run once its running steps settle.
    async fn fail_unavailable(&self, g: &Group<AppMachine>, run: &PipelineRun) {
        for (name, step) in &run.steps {
            let open = match step.status {
                StepStatus::Pending => true,
                StepStatus::Running => step.started < step.fan.total,
                _ => false,
            };
            if open {
                let reason = PIPELINE_UNAVAILABLE.to_owned();
                self.propose_step(g, &run.id, name, StepVerdict::Failed { reason })
                    .await;
            }
        }
    }

    /// Logs the decision unless it no longer applies (the step is not pending, or a fan-out's next
    /// runs are not these); apply judges it again.
    async fn propose_step(
        &self,
        g: &Group<AppMachine>,
        run: &str,
        step: &str,
        decision: StepVerdict,
    ) {
        let proposed = g
            .propose_led(|m, _, _| {
                let current = m
                    .pipeline_head(run)
                    .filter(|p| p.state == PipelineState::Running)
                    .and_then(|p| p.steps.get(step).cloned());
                let applies = current.is_some_and(|s| match &decision {
                    StepVerdict::More { runs, cached } => {
                        s.status == StepStatus::Running
                            && match (runs.first(), cached.first()) {
                                (Some(r), _) => r.run == run_id(run, step, s.started as usize),
                                (None, Some(c)) => c.index == s.started,
                                (None, None) => false,
                            }
                    }
                    StepVerdict::Failed { .. } => {
                        s.status == StepStatus::Pending
                            || (s.status == StepStatus::Running && s.started < s.fan.total)
                    }
                    _ => s.status == StepStatus::Pending,
                });
                if !applies {
                    return Proposal::Reply(Vec::new());
                }
                let mut cmd = ComponentCmd::PipelineStep(Box::new(StepDecisionEntry {
                    run: run.to_owned(),
                    step: step.to_owned(),
                    decision: decision.clone(),
                    ts_ms: self.stamp(m),
                }));
                Proposal::Append(entry_bytes(&mut cmd).0)
            })
            .await;
        if let Err(e) = proposed {
            warn!(run, step, error = %e, "step decision not logged");
        }
    }

    /// A registered pipeline by the hash of its canonical JSON.
    pub(crate) async fn pipeline_by_hash(&self, hash: &str) -> Result<Arc<Pipeline>, ApiError> {
        if let Some(p) = locked(&self.compute.pipelines.pipelines).get(hash) {
            return Ok(Arc::clone(p));
        }
        let bytes = self.pipeline_json(hash).await?;
        let pipeline: Pipeline =
            serde_json::from_slice(&bytes).map_err(|e| ApiError::internal(&e.to_string()))?;
        let pipeline = Arc::new(pipeline);
        remember(
            &self.compute.pipelines.pipelines,
            hash,
            Arc::clone(&pipeline),
        );
        Ok(pipeline)
    }

    /// The compute methods a compute component offers, with their caps, by its bundle hash.
    /// Read from its ABI after the compute engine's checks, never by compiling it: the
    /// component was compiled once, to verify it, when its release was installed.
    pub(crate) async fn caps_of_component(
        &self,
        bundle: &str,
    ) -> Result<Arc<BTreeMap<String, Caps>>, ApiError> {
        if let Some(c) = locked(&self.compute.pipelines.caps).get(bundle) {
            return Ok(Arc::clone(c));
        }
        let wasm = self.bundle_wasm(bundle).await?;
        let caps = off_workers(|| {
            self.compute_engine()
                .abi_of(&wasm)
                .map(|abi| crate::packages::pipelines::compute_caps(&abi))
        })
        .map_err(|e| ApiError::internal(&e.to_string()))?;
        let caps = Arc::new(caps);
        remember(&self.compute.pipelines.caps, bundle, Arc::clone(&caps));
        Ok(caps)
    }

    /// Logs the start of a pipeline run on the app's leader, which stamps it with its app clock.
    pub(crate) async fn start_pipeline_run(
        &self,
        app: &AppRecord,
        entry: PipelineStartEntry,
        caller: Caller,
        sys_index: Option<u64>,
    ) -> Result<crate::app::Applied, ApiError> {
        let args = serde_json::to_value(&entry).map_err(|e| ApiError::internal(&e.to_string()))?;
        let req = crate::node::CallRequest {
            sys_index,
            ..crate::node::CallRequest::host(app.app_id.clone(), "__pipeline_start", args, caller)
        };
        let a = self.call(&req).await?;
        self.kick_runs();
        Ok(a)
    }

    /// The scope of the run `entry` starts: each of its inputs the app alone holds (nothing
    /// refers to it, and it is the app's own) moves into it.
    fn run_scope_grant(m: &crate::app::AppMachine, entry: &PipelineStartEntry) -> RunScopeGrant {
        let blobs = m.blob_view();
        let files: BTreeSet<&String> = entry.inputs.values().flatten().collect();
        let inputs = files
            .into_iter()
            .filter(|id| {
                let Some(record) = crate::component::parse_hex32(id).and_then(|i| blobs.get(&i))
                else {
                    return false;
                };
                let seal = &record.file;
                record.refs == 0
                    && seal.scope.is_none()
                    && !seal.log
                    && !seal.output
                    && !seal.held
                    && seal.final_refs == 0
            })
            .cloned()
            .collect();
        RunScopeGrant { inputs }
    }

    /// Logs the cancel of a pipeline run on the app's leader.
    pub(crate) async fn cancel_pipeline_run(
        &self,
        app: &AppRecord,
        run: &str,
        caller: Caller,
        sys_index: Option<u64>,
    ) -> Result<crate::app::Applied, ApiError> {
        let req = crate::node::CallRequest {
            sys_index,
            ..crate::node::CallRequest::host(
                app.app_id.clone(),
                "__pipeline_cancel",
                serde_json::json!({ "run": run, "tsMs": 0 }),
                caller,
            )
        };
        let a = self.call(&req).await?;
        self.kick_runs();
        Ok(a)
    }

    /// Logs a byte body stored for the app as a file it holds, idle until a run takes it in.
    pub(crate) async fn add_pipeline_input(
        &self,
        app: &AppRecord,
        body: crate::component::CallBody,
        caller: Caller,
        sys_index: Option<u64>,
    ) -> Result<crate::app::Applied, ApiError> {
        let req = crate::node::CallRequest {
            sys_index,
            body: Some(body),
            ..crate::node::CallRequest::host(
                app.app_id.clone(),
                "__pipeline_input",
                Value::Null,
                caller,
            )
        };
        self.call(&req).await
    }

    /// Logs the owner's cancel of `job` on the app's leader.
    pub(crate) async fn cancel_job(
        &self,
        app: &AppRecord,
        job: &str,
        caller: Caller,
        sys_index: Option<u64>,
    ) -> Result<crate::app::Applied, ApiError> {
        let req = crate::node::CallRequest {
            sys_index,
            ..crate::node::CallRequest::host(
                app.app_id.clone(),
                "__job_cancel",
                serde_json::json!({ "job": job }),
                caller,
            )
        };
        let a = self.call(&req).await?;
        self.kick_runs();
        Ok(a)
    }

    /// Logs a hand-over of the app on its leader: each running job of an owner other than the one
    /// the leader reads then ends, so a late command ends nothing the current owner submitted.
    pub(crate) async fn end_transferred_jobs(&self, app: &str) {
        #[cfg(feature = "testing")]
        if self
            .probes
            .hand_over_lost
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let req = crate::node::CallRequest::host(
            app.to_owned(),
            "__jobs_transferred",
            serde_json::json!({}),
            Caller::System,
        );
        if self.call(&req).await.is_ok() {
            self.kick_runs();
        }
    }

    /// The leader's side of `__pipeline_start`, `__pipeline_cancel`, `__pipeline_input` and
    /// `__job_cancel`: the
    /// entry, stamped.
    pub(in crate::node) async fn component_pipeline_cmd(
        &self,
        g: &Group<AppMachine>,
        req: &crate::node::CallRequest,
    ) -> Result<crate::app::Applied, WriteError> {
        let p = g
            .propose_led(|m, _, _| {
                let ts_ms = self.stamp(m);
                let cmd = match req.method.as_str() {
                    "__pipeline_start" => {
                        serde_json::from_value::<PipelineStartEntry>(req.args.clone())
                            .map(|e| {
                                let run_scope = (e.retention.is_some() && e.final_steps.is_some())
                                    .then(|| Self::run_scope_grant(m, &e));
                                ComponentCmd::PipelineStart(Box::new(PipelineStartEntry {
                                    ts_ms,
                                    run_scope,
                                    own_uploads: true,
                                    ..e
                                }))
                            })
                            .ok()
                    }
                    "__pipeline_input" => req.body.clone().map(|b| ComponentCmd::File {
                        mark: b.mark,
                        ts_ms,
                        key: None,
                        uploader: Some(b.uploader),
                    }),
                    "__job_cancel" => serde_json::from_value(req.args["job"].clone())
                        .map(|job| ComponentCmd::JobCancel { job, ts_ms })
                        .ok(),
                    "__jobs_transferred" => self
                        .sys(|s| s.apps.records.get(&req.app_id).map(|a| a.owner.clone()))
                        .map(|owner| ComponentCmd::JobsTransferred { owner, ts_ms }),
                    _ => serde_json::from_value::<PipelineCancelEntry>(req.args.clone())
                        .map(|e| {
                            ComponentCmd::PipelineCancel(Box::new(PipelineCancelEntry {
                                ts_ms,
                                ..e
                            }))
                        })
                        .ok(),
                };
                match cmd {
                    Some(mut cmd) => Proposal::Append(entry_bytes(&mut cmd).0),
                    None => Proposal::Reply(Vec::new()),
                }
            })
            .await?;
        let a: crate::component::Applied = serde_json::from_slice(&p.output)
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        Ok(super::super::to_host_applied(a))
    }
}

#[cfg(test)]
mod tests {
    use calimero_pipeline::Limits;

    use super::*;
    use crate::component::{PipelineState, StepState, UsageCap};
    use crate::system::{PoolConfig, RunSlot, SystemState};
    use crate::types::Caller;

    /// A cache that knows no file and has no entry.
    fn plan(
        p: &Pipeline,
        run: &PipelineRun,
        caps: &BTreeMap<String, Caps>,
        room: usize,
    ) -> Vec<(String, StepVerdict)> {
        let view = CacheView {
            sha: &|_| None,
            hit: &|_| false,
            secrets: &[0; 32],
        };
        let by_bundle = BundleCaps::from([(run.compute_bundle.clone(), Arc::new(caps.clone()))]);
        super::plan(
            p,
            run,
            &by_bundle,
            (room, &mut QueueRoom::of(usize::MAX)),
            &view,
            &mut Builds::new(),
        )
    }

    const SOURCE: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: demo
params:
  limit: { type: number, default: 3 }
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs], limits: { fuel: 7, wallSecs: 9 } }
  b: { method: echo, inputs: [a.outputs], args: { value: a.result, limit: params.limit, fixed: [1, x] } }
  c: { method: echo, needs: [b] }
  d: { method: echo, needs: [c] }
";

    fn caps() -> BTreeMap<String, Caps> {
        let c = Caps {
            fuel: 100,
            memory_mib: 64,
            wall_secs: 30,
        };
        BTreeMap::from([("digest".to_owned(), c), ("echo".to_owned(), c)])
    }

    fn run_of(pipeline: &Pipeline) -> PipelineRun {
        PipelineRun {
            id: "r".into(),
            pipeline: pipeline.name.clone(),
            version: "1".into(),
            hash: String::new(),
            compute_bundle: "bundle".into(),
            modules: BTreeMap::new(),
            owner: "o".into(),
            inputs: BTreeMap::from([("docs".to_owned(), vec!["f1".to_owned(), "f2".to_owned()])]),
            input_files: BTreeMap::new(),
            params: BTreeMap::new(),
            caller: Caller::System,
            payer: "p".into(),
            start_ts_ms: 0,
            state: PipelineState::Running,
            cancel_requested: false,
            fail_fast: false,
            stopping: false,
            steps: pipeline
                .steps
                .keys()
                .map(|k| (k.clone(), StepState::default()))
                .collect(),
            end_ts_ms: None,
            cost: None,
            cost_so_far: 0,
            usage: None,
            usage_so_far: Units::default(),
            usage_held: Units::default(),
            retry_of: None,
            limits: BTreeMap::new(),
            key: None,
            secret_params: BTreeSet::new(),
            final_steps: None,
            final_files: BTreeMap::new(),
            retention: None,
        }
    }

    fn set(run: &mut PipelineRun, step: &str, status: StepStatus) {
        run.steps.get_mut(step).unwrap().status = status;
    }

    fn start_of(plan: &[(String, StepVerdict)], step: &str) -> StepRun {
        match plan.iter().find(|(s, _)| s == step) {
            Some((_, StepVerdict::Start { runs, .. })) => runs[0].clone(),
            other => panic!("{step} did not start: {other:?}"),
        }
    }

    fn failure(plan: &[(String, StepVerdict)], step: &str) -> String {
        match plan.iter().find(|(s, _)| s == step) {
            Some((_, StepVerdict::Failed { reason })) => reason.clone(),
            other => panic!("{step} did not fail: {other:?}"),
        }
    }

    #[test]
    fn only_the_steps_whose_needs_are_done_start_and_with_lowered_caps() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let run = run_of(&p);
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 1, "{decided:?}");
        let a = start_of(&decided, "a");
        assert_eq!(a.run, "r.a.0");
        assert_eq!(a.inputs, vec!["f1".to_owned(), "f2".to_owned()]);
        assert_eq!(
            (a.caps.fuel, a.caps.memory_mib, a.caps.wall_secs),
            (7, 64, 9),
            "limits lower the method's caps"
        );
        assert!(a.args.0.is_empty(), "no args is no bytes");
    }

    #[test]
    fn a_step_gets_its_needs_outputs_its_params_and_its_needs_result() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        set(&mut run, "a", StepStatus::Succeeded);
        let a = run.steps.get_mut("a").unwrap();
        a.run_outputs = BTreeMap::from([(
            0,
            vec![crate::component::RunInputRef {
                id: "out1".into(),
                size: 1,
                sha256: String::new(),
            }],
        )]);
        a.run_results = BTreeMap::from([(0, Bytes(b"[\"h1\"]".to_vec()))]);
        let b = start_of(&plan(&p, &run, &caps(), 10), "b");
        assert_eq!(b.inputs, vec!["out1".to_owned()]);
        let args: Value = serde_json::from_slice(&b.args.0).unwrap();
        assert_eq!(
            args,
            json!({ "value": ["h1"], "limit": 3, "fixed": [1, "x"] })
        );
        run.params.insert("limit".into(), json!(8));
        let b = start_of(&plan(&p, &run, &caps(), 10), "b");
        let args: Value = serde_json::from_slice(&b.args.0).unwrap();
        assert_eq!(args["limit"], json!(8), "the run's value beats the default");
    }

    #[test]
    fn a_failed_step_fails_everything_downstream_in_one_pass() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        set(&mut run, "a", StepStatus::Failed);
        let decided = plan(&p, &run, &caps(), 10);
        let verdicts: Vec<_> = decided.iter().map(|(s, v)| (s.as_str(), v)).collect();
        assert_eq!(
            verdicts,
            vec![
                ("b", &StepVerdict::UpstreamFailed),
                ("c", &StepVerdict::UpstreamFailed),
                ("d", &StepVerdict::UpstreamFailed),
            ]
        );
    }

    #[test]
    fn a_cancelled_run_ends_every_pending_step_and_starts_none() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        run.cancel_requested = true;
        set(&mut run, "a", StepStatus::Running);
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 3);
        assert!(decided.iter().all(|(_, v)| *v == StepVerdict::Cancelled));
    }

    #[test]
    fn a_step_waits_while_the_app_has_no_room_and_a_running_one_is_left_alone() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        assert!(plan(&p, &run, &caps(), 0).is_empty());
        set(&mut run, "a", StepStatus::Running);
        assert!(plan(&p, &run, &caps(), 10).is_empty());
    }

    #[test]
    fn a_step_that_cannot_be_built_fails_with_a_stable_code() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        run.inputs.insert(
            "docs".into(),
            (0..=host::MAX_PIPELINE_RUN_INPUTS)
                .map(|i| format!("f{i}"))
                .collect(),
        );
        assert_eq!(
            failure(&plan(&p, &run, &caps(), 10), "a"),
            "TOO_MANY_INPUTS"
        );

        let mut run = run_of(&p);
        assert_eq!(
            failure(&plan(&p, &run, &BTreeMap::new(), 10), "a"),
            "UNKNOWN_METHOD"
        );

        set(&mut run, "a", StepStatus::Succeeded);
        assert_eq!(failure(&plan(&p, &run, &caps(), 10), "b"), "NO_RESULT");
        run.steps.get_mut("a").unwrap().run_results =
            BTreeMap::from([(0, Bytes(b"not json".to_vec()))]);
        assert_eq!(failure(&plan(&p, &run, &caps(), 10), "b"), "BAD_RESULT");
        let big = format!("[\"{}\"]", "x".repeat(host::MAX_COMPUTE_ARGS_BYTES));
        run.steps.get_mut("a").unwrap().run_results =
            BTreeMap::from([(0, Bytes(big.into_bytes()))]);
        assert_eq!(failure(&plan(&p, &run, &caps(), 10), "b"), "ARGS_TOO_LARGE");
    }

    const FAN_HEAD: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: fan
inputs:
  docs: { kind: files }
  model: { kind: files }
  extra: { kind: files }
steps:
";

    fn fan_pipeline(steps: &str) -> Pipeline {
        calimero_pipeline::compile(&format!("{FAN_HEAD}{steps}")).unwrap()
    }

    fn fan_run(p: &Pipeline, docs: usize) -> PipelineRun {
        let mut run = run_of(p);
        let docs = (0..docs).map(|i| format!("d{i}")).collect();
        run.inputs = BTreeMap::from([
            ("docs".to_owned(), docs),
            ("model".to_owned(), vec!["m".to_owned()]),
            ("extra".to_owned(), vec!["x".to_owned()]),
        ]);
        run
    }

    fn started(plan: &[(String, StepVerdict)], step: &str) -> (Vec<StepRun>, FanOut) {
        match plan.iter().find(|(s, _)| s == step) {
            Some((_, StepVerdict::Start { runs, fan, .. })) => (runs.clone(), *fan),
            other => panic!("{step} did not start: {other:?}"),
        }
    }

    fn inputs_of(runs: &[StepRun]) -> Vec<Vec<&str>> {
        runs.iter()
            .map(|r| r.inputs.iter().map(String::as_str).collect())
            .collect()
    }

    fn out_ref(id: &str) -> crate::component::RunInputRef {
        crate::component::RunInputRef {
            id: id.into(),
            size: 1,
            sha256: String::new(),
        }
    }

    #[test]
    fn a_fan_out_runs_once_per_item_with_the_item_before_the_steps_other_inputs() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 9, inputs: [inputs.model] }\n");
        let (runs, fan) = started(&plan(&p, &fan_run(&p, 3), &caps(), 10), "each");
        assert_eq!(inputs_of(&runs), [["d0", "m"], ["d1", "m"], ["d2", "m"]]);
        assert_eq!(runs[2].run, "r.each.2");
        assert_eq!(
            fan,
            FanOut {
                total: 3,
                items: 3,
                batch: 1,
                allowed: 0
            }
        );
    }

    #[test]
    fn a_step_with_no_inputs_of_its_own_gets_just_the_item_files() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 9 }\n");
        let (runs, _) = started(&plan(&p, &fan_run(&p, 2), &caps(), 10), "each");
        assert_eq!(inputs_of(&runs), [["d0"], ["d1"]]);
    }

    #[test]
    fn item_stands_where_the_step_writes_it() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 9, inputs: [inputs.model, item, inputs.extra] }\n");
        let (runs, _) = started(&plan(&p, &fan_run(&p, 2), &caps(), 10), "each");
        assert_eq!(inputs_of(&runs), [["m", "d0", "x"], ["m", "d1", "x"]]);
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 9, inputs: [inputs.model, item] }\n");
        let (runs, _) = started(&plan(&p, &fan_run(&p, 1), &caps(), 10), "each");
        assert_eq!(inputs_of(&runs), [["m", "d0"]], "last");
    }

    #[test]
    fn a_batch_groups_items_in_order_into_fewer_runs() {
        let p = fan_pipeline("  each: { method: echo, forEach: inputs.docs, maxItems: 9, batch: 2, args: { files: item } }\n");
        let (runs, fan) = started(&plan(&p, &fan_run(&p, 5), &caps(), 10), "each");
        assert_eq!(
            inputs_of(&runs),
            [vec!["d0", "d1"], vec!["d2", "d3"], vec!["d4"]]
        );
        assert_eq!((fan.total, fan.items, fan.batch), (3, 5, 2));
        let args: Value = serde_json::from_slice(&runs[0].args.0).unwrap();
        assert_eq!(args, json!({ "files": ["d0", "d1"] }));
        let args: Value = serde_json::from_slice(&runs[2].args.0).unwrap();
        assert_eq!(args, json!({ "files": "d4" }), "a batch of one is the item");
    }

    fn results_run(p: &Pipeline, results: &[&str]) -> PipelineRun {
        let mut run = fan_run(p, 1);
        set(&mut run, "a", StepStatus::Succeeded);
        run.steps.get_mut("a").unwrap().run_results = results
            .iter()
            .enumerate()
            .map(|(i, r)| (u32::try_from(i).unwrap(), Bytes(r.as_bytes().to_vec())))
            .collect();
        run
    }

    const OVER_RESULTS: &str = "  a: { method: digest }
  each: { method: echo, forEach: a.results, maxItems: 9, args: { v: item } }
";

    #[test]
    fn a_results_fan_out_passes_each_value_as_the_item() {
        let p = fan_pipeline(OVER_RESULTS);
        let run = results_run(&p, &["1", "{\"k\":2}"]);
        let (runs, fan) = started(&plan(&p, &run, &caps(), 10), "each");
        let args: Vec<Value> = runs
            .iter()
            .map(|r| serde_json::from_slice(&r.args.0).unwrap())
            .collect();
        assert_eq!(args, [json!({ "v": 1 }), json!({ "v": { "k": 2 } })]);
        assert!(runs.iter().all(|r| r.inputs.is_empty()));
        assert_eq!(fan.items, 2);
    }

    #[test]
    fn a_fan_out_over_results_that_passed_their_bound_fails_the_referencing_step() {
        let p = fan_pipeline(OVER_RESULTS);
        let mut run = results_run(&p, &[]);
        run.steps.get_mut("a").unwrap().results_too_large = true;
        assert_eq!(
            failure(&plan(&p, &run, &caps(), 10), "each"),
            "RESULTS_TOO_LARGE"
        );
        let p = fan_pipeline(
            "  a: { method: digest }\n  b: { method: echo, args: { all: a.results } }\n",
        );
        let mut run = results_run(&p, &["1"]);
        assert!(!started(&plan(&p, &run, &caps(), 10), "b").0[0]
            .args
            .0
            .is_empty());
        run.steps.get_mut("a").unwrap().results_too_large = true;
        assert_eq!(
            failure(&plan(&p, &run, &caps(), 10), "b"),
            "RESULTS_TOO_LARGE"
        );
    }

    #[test]
    fn an_empty_list_skips_the_step_and_too_many_items_fail_it_before_any_run() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 3 }\n");
        let decided = plan(&p, &fan_run(&p, 0), &caps(), 10);
        assert_eq!(decided, vec![("each".to_owned(), StepVerdict::Skipped)]);
        assert_eq!(
            failure(&plan(&p, &fan_run(&p, 4), &caps(), 10), "each"),
            "TOO_MANY_ITEMS"
        );
        started(&plan(&p, &fan_run(&p, 3), &caps(), 10), "each");
    }

    #[test]
    fn waves_respect_max_parallel_and_the_apps_room() {
        let p = fan_pipeline(
            "  each: { method: digest, forEach: inputs.docs, maxItems: 20, maxParallel: 3 }\n",
        );
        let mut run = fan_run(&p, 10);
        let (first, fan) = started(&plan(&p, &run, &caps(), 10), "each");
        assert_eq!(first.len(), 3, "maxParallel");
        assert_eq!(fan.total, 10);
        assert_eq!(
            started(&plan(&p, &run, &caps(), 2), "each").0.len(),
            2,
            "room"
        );
        assert!(plan(&p, &run, &caps(), 0).is_empty());

        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.runs = (0..3).map(|i| format!("r.each.{i}")).collect();
        step.started = 3;
        assert!(plan(&p, &run, &caps(), 10).is_empty(), "three are active");
        run.steps.get_mut("each").unwrap().finished = 1;
        let decided = plan(&p, &run, &caps(), 10);
        let StepVerdict::More { runs, .. } = &decided[0].1 else {
            panic!("{decided:?}")
        };
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run, "r.each.3", "the next index");
        assert_eq!(runs[0].inputs, ["d3"]);
        assert!(plan(&p, &run, &caps(), 0).is_empty());
        run.steps.get_mut("each").unwrap().finished = 3;
        let decided = plan(&p, &run, &caps(), 10);
        let StepVerdict::More { runs, .. } = &decided[0].1 else {
            panic!("{decided:?}")
        };
        assert_eq!(runs.len(), 3, "up to maxParallel again");
    }

    #[test]
    fn waves_wait_for_the_queue_and_a_step_with_none_active_still_starts_one() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 20 }\n");
        let mut run = fan_run(&p, 10);
        let view = CacheView {
            sha: &|_| None,
            hit: &|_| false,
            secrets: &[0; 32],
        };
        let by_bundle = BundleCaps::from([(run.compute_bundle.clone(), Arc::new(caps()))]);
        let queued = |run: &PipelineRun, places| {
            let room = (10, &mut QueueRoom::of(places));
            super::plan(&p, run, &by_bundle, room, &view, &mut Builds::new())
        };
        let (first, fan) = started(&queued(&run, 2), "each");
        assert_eq!(first.len(), 2, "what the queue grants");
        assert_eq!(started(&queued(&run, 0), "each").0.len(), 1, "never none");

        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.runs = (0..2).map(|i| format!("r.each.{i}")).collect();
        step.started = 2;
        assert!(queued(&run, 0).is_empty(), "two are active");
        run.steps.get_mut("each").unwrap().finished = 2;
        let decided = queued(&run, 0);
        let StepVerdict::More { runs, .. } = &decided[0].1 else {
            panic!("{decided:?}")
        };
        assert_eq!(runs.len(), 1, "none active: one waits in the queue");
    }

    /// A system state with pools `(name, runs per node, memory)`, job nodes `(id, pool)` and `slots`
    /// granted to payer `p`.
    fn system(pools: &[(&str, u32, u32)], nodes: &[(u64, &str)], slots: usize) -> SystemState {
        let mut s = SystemState::default();
        for (name, runs, memory) in pools {
            let config = PoolConfig {
                runs_per_node: *runs,
                max_memory_mib: *memory,
            };
            let _prev = s.fleet.pools.insert((*name).to_owned(), config);
        }
        for (id, pool) in nodes {
            let node = json!({ "id": id, "addr": "http://j", "role": "job", "pool": pool });
            let _prev = s
                .fleet
                .nodes
                .insert(*id, serde_json::from_value(node).unwrap());
        }
        let runs = s.compute.runs.entry("app".to_owned()).or_default();
        for i in 0..slots {
            let slot = RunSlot {
                payer: "p".into(),
                fuel: 1,
                seq: i as u64,
                granted: true,
                refused: false,
                pool: String::new(),
            };
            let _prev = runs.insert(format!("old{i}"), slot);
        }
        s
    }

    #[test]
    fn an_idle_step_queues_one_run_on_a_pool_with_no_job_node_or_no_free_place() {
        let view = CacheView {
            sha: &|_| None,
            hit: &|_| false,
            secrets: &[0; 32],
        };
        let plan_on = |step: &str, s: &SystemState| {
            let p = fan_pipeline(step);
            let run = fan_run(&p, 10);
            let by_bundle = BundleCaps::from([(run.compute_bundle.clone(), Arc::new(caps()))]);
            let room = (10, &mut s.queue_room("p"));
            started(
                &super::plan(&p, &run, &by_bundle, room, &view, &mut Builds::new()),
                "each",
            )
            .0
            .len()
        };
        let pools = system(
            &[("standard", 2, 4096), ("spare", 4, 8192)],
            &[(5, "standard")],
            0,
        );
        let each = "  each: { method: digest, forEach: inputs.docs, maxItems: 20 }\n";
        assert_eq!(plan_on(each, &pools), 2, "standard's two places");
        let spare = "  each: { method: digest, forEach: inputs.docs, maxItems: 20, pool: spare }\n";
        assert_eq!(
            plan_on(spare, &pools),
            1,
            "spare has no job node: one waits in the queue"
        );
        // Slots of runs that ended stay granted until their release commits.
        let stale = system(&[], &[(5, "")], 2);
        assert_eq!(plan_on(each, &stale), 1, "no free place yet");
    }

    /// A table that prices a run of `caps()` at 20 at worst.
    fn capped(run: &mut PipelineRun, max_cost: u64) {
        let table = calimero_pipeline::PriceTable {
            version: 1,
            fuel_per_vcpu_second: 100,
            vcpu_second: 10,
            gib_second: 5,
            connector_gib: 0,
            storage_gib_month: 0,
            egress_gib: 0,
        };
        run.cost = Some(CostCap {
            max_cost,
            price_version: 1,
            table,
            worst_case: 0,
        });
    }

    fn is_cost_cap(v: &StepVerdict) -> bool {
        matches!(v, StepVerdict::Failed { reason } if reason == COST_CAP)
    }

    #[test]
    fn a_first_wave_is_cut_to_what_the_cost_cap_affords_and_the_step_stops() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 20 }\n");
        let mut run = fan_run(&p, 10);
        capped(&mut run, 65);
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 2, "{decided:?}");
        assert_eq!(
            started(&decided, "each").0.len(),
            3,
            "three worst cases fit"
        );
        assert!(is_cost_cap(&decided[1].1), "{decided:?}");
        capped(&mut run, 1_000);
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 1, "a cap that covers the step stops nothing");
        assert_eq!(started(&decided, "each").0.len(), 10);
    }

    fn budgeted(run: &mut PipelineRun, fuel: u64, wall_ms: u64) {
        run.usage = Some(UsageCap {
            max_usage: Units { fuel, wall_ms },
            worst_case: Units::default(),
        });
    }

    fn is_budget_spent(v: &StepVerdict) -> bool {
        matches!(v, StepVerdict::Failed { reason } if reason == BUDGET_EXHAUSTED)
    }

    const EACH: &str = "  each: { method: digest, forEach: inputs.docs, maxItems: 20 }\n";

    #[test]
    fn each_job_of_a_wave_is_granted_what_is_left_of_the_fuel_budget() {
        let p = fan_pipeline(EACH);
        let mut run = fan_run(&p, 10);
        budgeted(&mut run, 350, 1_000_000_000);
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 1, "the jobs hold the rest: {decided:?}");
        let (runs, _) = started(&decided, "each");
        let fuel: Vec<u64> = runs.iter().map(|r| r.caps.fuel).collect();
        assert_eq!(
            fuel,
            [100, 100, 100, 50],
            "three full grants and what is left"
        );
        assert!(
            runs.iter().all(|r| r.caps.wall_secs == 30),
            "wall time was ample"
        );
    }

    #[test]
    fn each_job_of_a_wave_is_granted_what_is_left_of_the_wall_budget() {
        let p = fan_pipeline(EACH);
        let mut run = fan_run(&p, 10);
        budgeted(&mut run, u64::MAX, 100_500);
        let (runs, _) = started(&plan(&p, &run, &caps(), 10), "each");
        let wall: Vec<u32> = runs.iter().map(|r| r.caps.wall_secs).collect();
        assert_eq!(wall, [30, 30, 30, 10], "whole seconds, 500 ms left unspent");
        assert!(runs.iter().all(|r| r.caps.fuel == 100));
    }

    #[test]
    fn what_a_run_has_used_or_holds_is_not_left_to_grant() {
        let p = fan_pipeline(EACH);
        let mut run = fan_run(&p, 10);
        budgeted(&mut run, 350, 1_000_000_000);
        run.usage_so_far = Units {
            fuel: 100,
            wall_ms: 0,
        };
        run.usage_held = Units {
            fuel: 50,
            wall_ms: 0,
        };
        let (runs, _) = started(&plan(&p, &run, &caps(), 10), "each");
        let fuel: Vec<u64> = runs.iter().map(|r| r.caps.fuel).collect();
        assert_eq!(fuel, [100, 100], "350 less 100 used and 50 held");
    }

    #[test]
    fn a_budget_above_what_the_jobs_can_use_cuts_nothing() {
        let p = fan_pipeline(EACH);
        let mut run = fan_run(&p, 10);
        budgeted(&mut run, u64::MAX, u64::MAX);
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 1);
        let (runs, _) = started(&decided, "each");
        assert_eq!(runs.len(), 10);
        assert!(runs
            .iter()
            .all(|r| (r.caps.fuel, r.caps.wall_secs) == (100, 30)));
    }

    #[test]
    fn a_step_that_no_job_can_start_under_fails_with_the_budget() {
        let p = fan_pipeline(EACH);
        for (fuel, wall_ms) in [(1_000, 999), (0, 1_000_000)] {
            let mut run = fan_run(&p, 10);
            budgeted(&mut run, fuel, wall_ms);
            let decided = plan(&p, &run, &caps(), 10);
            assert_eq!(decided.len(), 1, "{decided:?}");
            assert!(
                is_budget_spent(&decided[0].1),
                "{fuel} fuel, {wall_ms} ms: {decided:?}"
            );
        }
    }

    #[test]
    fn a_pending_step_waits_for_the_jobs_that_hold_the_budget() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        budgeted(&mut run, 100, 30_000);
        run.usage_held = Units {
            fuel: 100,
            wall_ms: 30_000,
        };
        assert!(
            plan(&p, &run, &caps(), 10).is_empty(),
            "nothing left, but it comes back"
        );
        run.usage_held = Units::default();
        run.usage_so_far = Units {
            fuel: 100,
            wall_ms: 30_000,
        };
        let decided = plan(&p, &run, &caps(), 10);
        assert!(is_budget_spent(&decided[0].1), "{decided:?}");
    }

    #[test]
    fn a_running_fan_out_waits_for_its_jobs_then_stops_when_nothing_comes_back() {
        let p = fan_pipeline(
            "  each: { method: digest, forEach: inputs.docs, maxItems: 20, maxParallel: 5 }\n",
        );
        let mut run = fan_run(&p, 10);
        budgeted(&mut run, 350, 1_000_000_000);
        let (_, fan) = started(&plan(&p, &run, &caps(), 10), "each");
        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.runs = (0..4).map(|i| format!("r.each.{i}")).collect();
        step.started = 4;
        run.usage_held = Units {
            fuel: 350,
            wall_ms: 120_000,
        };
        assert!(
            plan(&p, &run, &caps(), 10).is_empty(),
            "the four hold all of it"
        );

        // Two ended having used 60 of their 200; the rest is still held.
        run.steps.get_mut("each").unwrap().finished = 2;
        run.usage_held = Units {
            fuel: 150,
            wall_ms: 60_000,
        };
        run.usage_so_far = Units {
            fuel: 60,
            wall_ms: 1_000,
        };
        let decided = plan(&p, &run, &caps(), 10);
        let StepVerdict::More { runs, .. } = &decided[0].1 else {
            panic!("{decided:?}")
        };
        let fuel: Vec<u64> = runs.iter().map(|r| r.caps.fuel).collect();
        assert_eq!(
            fuel,
            [100, 40],
            "140 came back: one full job and what is left"
        );

        run.steps.get_mut("each").unwrap().finished = 4;
        run.usage_held = Units::default();
        run.usage_so_far = Units {
            fuel: 350,
            wall_ms: 120_000,
        };
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 1, "no wave, only the stop: {decided:?}");
        assert!(is_budget_spent(&decided[0].1));
    }

    #[test]
    fn a_retrys_limits_replace_the_pipelines_own_within_the_methods_caps() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        // `a` has fuel 7 and wallSecs 9 in the pipeline; the cap is 100 fuel.
        run.limits = BTreeMap::from([(
            "a".to_owned(),
            Limits {
                fuel: Some(60),
                ..Limits::default()
            },
        )]);
        let a = start_of(&plan(&p, &run, &caps(), 10), "a");
        assert_eq!(
            (a.caps.fuel, a.caps.wall_secs),
            (60, 9),
            "fuel raised, wall kept"
        );
        run.limits.get_mut("a").unwrap().fuel = Some(5_000);
        let a = start_of(&plan(&p, &run, &caps(), 10), "a");
        assert_eq!(a.caps.fuel, 100, "never above the method's cap");
    }

    #[test]
    fn a_wave_the_parallelism_cuts_anyway_is_not_stopped_by_the_cap() {
        let p = fan_pipeline(
            "  each: { method: digest, forEach: inputs.docs, maxItems: 20, maxParallel: 2 }\n",
        );
        let mut run = fan_run(&p, 10);
        capped(&mut run, 65);
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 1, "{decided:?}");
        assert_eq!(started(&decided, "each").0.len(), 2);
    }

    #[test]
    fn a_next_run_that_does_not_fit_fails_the_step_instead_of_starting() {
        let p = fan_pipeline(
            "  each: { method: digest, forEach: inputs.docs, maxItems: 20, maxParallel: 5 }\n",
        );
        let mut run = fan_run(&p, 10);
        capped(&mut run, 65);
        let (_, fan) = started(&plan(&p, &run, &caps(), 10), "each");
        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.runs = (0..3).map(|i| format!("r.each.{i}")).collect();
        step.started = 3;
        step.run_cost = 20;
        let decided = plan(&p, &run, &caps(), 10);
        assert_eq!(decided.len(), 1, "no wave, only the stop: {decided:?}");
        assert!(is_cost_cap(&decided[0].1));
        let step = run.steps.get_mut("each").unwrap();
        step.capped = true;
        assert!(
            plan(&p, &run, &caps(), 10).is_empty(),
            "a capped step is left alone"
        );
    }

    #[test]
    fn finished_runs_free_the_cap_by_what_they_used() {
        let p = fan_pipeline(
            "  each: { method: digest, forEach: inputs.docs, maxItems: 20, maxParallel: 5 }\n",
        );
        let mut run = fan_run(&p, 10);
        capped(&mut run, 65);
        let (_, fan) = started(&plan(&p, &run, &caps(), 10), "each");
        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.runs = (0..3).map(|i| format!("r.each.{i}")).collect();
        step.started = 3;
        step.run_cost = 20;
        step.finished = 3;
        step.cost = 6;
        let decided = plan(&p, &run, &caps(), 10);
        let StepVerdict::More { runs, .. } = &decided[0].1 else {
            panic!("{decided:?}")
        };
        assert_eq!(runs.len(), 2, "6 used leaves room for two of 20 under 65");
        assert!(is_cost_cap(&decided[1].1), "{decided:?}");
    }

    #[test]
    fn a_running_fan_out_stops_when_failures_pass_the_allowance_or_the_run_ends() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 20, maxParallel: 3, allowFailures: 1 }\n");
        let mut run = fan_run(&p, 10);
        let (_, fan) = started(&plan(&p, &run, &caps(), 10), "each");
        assert_eq!(fan.allowed, 1);
        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.runs = (0..3).map(|i| format!("r.each.{i}")).collect();
        step.started = 3;
        step.finished = 3;
        step.failed_items = 1;
        assert_eq!(plan(&p, &run, &caps(), 10).len(), 1, "at the allowance");
        run.steps.get_mut("each").unwrap().failed_items = 2;
        assert!(plan(&p, &run, &caps(), 10).is_empty(), "one over");
        run.steps.get_mut("each").unwrap().failed_items = 0;
        run.stopping = true;
        assert!(plan(&p, &run, &caps(), 10).is_empty());
    }

    #[test]
    fn the_allowance_is_a_count_or_a_share_of_the_items_rounded_down() {
        let allowed = |spec: &str, docs: usize| {
            let p = fan_pipeline(&format!("  each: {{ method: digest, forEach: inputs.docs, maxItems: 200, allowFailures: {spec} }}\n"));
            started(&plan(&p, &fan_run(&p, docs), &caps(), 10), "each")
                .1
                .allowed
        };
        assert_eq!(allowed("5%", 100), 5);
        assert_eq!(allowed("5%", 39), 1);
        assert_eq!(allowed("3%", 10), 0);
        assert_eq!(allowed("100%", 7), 7);
        assert_eq!(allowed("3", 100), 3);
        assert_eq!(allowed("30", 4), 4, "never more than the items");
    }

    #[test]
    fn a_collect_gets_every_output_of_the_fan_out_in_item_order_then_its_own_inputs() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 200 }\n  all: { method: digest, collect: each.outputs, inputs: [inputs.model] }\n");
        let mut run = fan_run(&p, 100);
        set(&mut run, "each", StepStatus::Succeeded);
        let outputs = &mut run.steps.get_mut("each").unwrap().run_outputs;
        for i in (0..100u32).rev().filter(|i| i % 10 != 3) {
            outputs.insert(i, vec![out_ref(&format!("o{i}"))]);
        }
        let (runs, fan) = started(&plan(&p, &run, &caps(), 10), "all");
        assert_eq!(fan, FanOut::SINGLE);
        let inputs = &runs[0].inputs;
        assert_eq!(inputs.len(), 91, "the failed items' outputs are absent");
        assert!(inputs.len() > host::MAX_RUN_INPUTS);
        assert_eq!((inputs[0].as_str(), inputs[1].as_str()), ("o0", "o1"));
        assert_eq!(inputs[90], "m");
        assert_eq!(inputs[89], "o99");
    }

    #[test]
    fn a_start_of_a_full_collect_fits_one_log_entry() {
        let inputs = (0..host::MAX_PIPELINE_RUN_INPUTS)
            .map(|i| format!("{i:064x}"))
            .collect();
        let runs = vec![StepRun {
            run: "r.all.0".into(),
            method: "digest".into(),
            args: Bytes(Vec::new()),
            inputs,
            caps: RunCaps {
                fuel: 1,
                memory_mib: 1,
                wall_secs: 1,
            },
            compute_bundle: None,
            cache_key: None,
            pool: None,
        }];
        let mut cmd = ComponentCmd::PipelineStep(Box::new(StepDecisionEntry {
            run: "r".into(),
            step: "all".into(),
            decision: StepVerdict::Start {
                runs,
                fan: FanOut::SINGLE,
                cached: Vec::new(),
            },
            ts_ms: 1,
        }));
        let bytes = entry_bytes(&mut cmd).0;
        assert!(
            bytes.len() < calimero_log::MAX_ENTRY_BYTES,
            "{}",
            bytes.len()
        );
    }

    #[test]
    fn a_wave_of_a_fan_out_with_large_args_fits_one_log_entry() {
        let big = "a".repeat(50_000);
        let p = fan_pipeline(&format!(
            "  each: {{ method: digest, forEach: inputs.docs, maxItems: 200, args: {{ blob: \"{big}\" }} }}\n"
        ));
        let run = fan_run(&p, 100);
        let (runs, fan) = started(&plan(&p, &run, &caps(), 64), "each");
        assert!(!runs.is_empty() && runs.len() < 64, "{}", runs.len());
        let mut cmd = ComponentCmd::PipelineStep(Box::new(StepDecisionEntry {
            run: "r".into(),
            step: "each".into(),
            decision: StepVerdict::Start {
                runs,
                fan,
                cached: Vec::new(),
            },
            ts_ms: 1,
        }));
        let bytes = entry_bytes(&mut cmd).0;
        assert!(
            bytes.len() <= calimero_log::MAX_ENTRY_BYTES,
            "{}",
            bytes.len()
        );
    }

    #[test]
    fn later_waves_of_a_large_fan_out_continue_until_every_run_started() {
        let big = "a".repeat(50_000);
        let p = fan_pipeline(&format!(
            "  each: {{ method: digest, forEach: inputs.docs, maxItems: 200, args: {{ blob: \"{big}\" }} }}\n"
        ));
        let mut run = fan_run(&p, 100);
        let (first, fan) = started(&plan(&p, &run, &caps(), 64), "each");
        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.started = first.len() as u32;
        let mut waves = 1;
        while run.steps["each"].started < 100 {
            let decided = plan(&p, &run, &caps(), 64);
            let StepVerdict::More { runs, .. } = &decided[0].1 else {
                panic!("{decided:?}")
            };
            assert!(!runs.is_empty() && runs.len() < 64);
            assert_eq!(
                runs[0].run,
                run_id("r", "each", run.steps["each"].started as usize)
            );
            let step = run.steps.get_mut("each").unwrap();
            step.started += runs.len() as u32;
            waves += 1;
        }
        assert!(waves > 2, "{waves}");
    }

    #[test]
    fn a_run_too_large_for_one_log_entry_fails_its_step() {
        let p = fan_pipeline("  all: { method: digest, inputs: [inputs.docs] }\n");
        let mut run = fan_run(&p, 0);
        let ids = (0..host::MAX_PIPELINE_RUN_INPUTS).map(|i| format!("{i:0120x}"));
        run.inputs.insert("docs".to_owned(), ids.collect());
        assert_eq!(
            failure(&plan(&p, &run, &caps(), 64), "all"),
            "RUN_TOO_LARGE"
        );
    }

    #[test]
    fn a_plan_never_decides_a_step_twice() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        set(&mut run, "a", StepStatus::Failed);
        let first = plan(&p, &run, &caps(), 10);
        for (step, _) in &first {
            set(&mut run, step, StepStatus::UpstreamFailed);
        }
        assert!(plan(&p, &run, &caps(), 10).is_empty());
    }

    /// `plan` with a cache that hashes a file as `content` says (its id when not listed) and
    /// answers the keys in `hits`.
    fn plan_with(
        p: &Pipeline,
        run: &PipelineRun,
        room: usize,
        builds: &mut Builds,
    ) -> Vec<(String, StepVerdict)> {
        let view = CacheView {
            sha: &|_| None,
            hit: &|_| false,
            secrets: &[0; 32],
        };
        let by_bundle = BundleCaps::from([(run.compute_bundle.clone(), Arc::new(caps()))]);
        super::plan(
            p,
            run,
            &by_bundle,
            (room, &mut QueueRoom::of(usize::MAX)),
            &view,
            builds,
        )
    }

    fn cplan(
        p: &Pipeline,
        run: &PipelineRun,
        caps: &BTreeMap<String, Caps>,
        room: usize,
        content: &BTreeMap<&str, &str>,
        hits: &HashSet<String>,
    ) -> Vec<(String, StepVerdict)> {
        let view = CacheView {
            sha: &|id| Some((*content.get(id).unwrap_or(&id)).to_owned()),
            hit: &|key| hits.contains(key),
            secrets: &[0; 32],
        };
        let by_bundle = BundleCaps::from([(run.compute_bundle.clone(), Arc::new(caps.clone()))]);
        super::plan(
            p,
            run,
            &by_bundle,
            (room, &mut QueueRoom::of(usize::MAX)),
            &view,
            &mut Builds::new(),
        )
    }

    fn key_of(
        p: &Pipeline,
        run: &PipelineRun,
        caps: &BTreeMap<String, Caps>,
        c: &[(&str, &str)],
    ) -> String {
        let content = c.iter().copied().collect();
        let decided = cplan(p, run, caps, 10, &content, &HashSet::new());
        start_of(&decided, "a").cache_key.expect("no key")
    }

    #[test]
    fn the_key_changes_with_what_a_run_computes_and_not_with_a_file_id_or_its_caps() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let run = run_of(&p);
        let base = key_of(&p, &run, &caps(), &[]);
        assert_eq!(base, key_of(&p, &run, &caps(), &[]), "stable");

        let mut other = run.clone();
        other.compute_bundle = "bundle-2".into();
        assert_ne!(base, key_of(&p, &other, &caps(), &[]), "bundle");

        let method =
            calimero_pipeline::compile(&SOURCE.replace("a: { method: digest", "a: { method: echo"))
                .unwrap();
        assert_ne!(
            base,
            key_of(&method, &run_of(&method), &caps(), &[]),
            "method"
        );

        let args = calimero_pipeline::compile(&SOURCE.replace(
            "a: { method: digest,",
            "a: { method: digest, args: { n: 1 },",
        ))
        .unwrap();
        assert_ne!(base, key_of(&args, &run_of(&args), &caps(), &[]), "args");

        assert_ne!(
            base,
            key_of(&p, &run, &caps(), &[("f1", "changed")]),
            "an input's content"
        );

        let mut lower = caps();
        lower.get_mut("digest").unwrap().fuel = 50;
        let tight = calimero_pipeline::compile(&SOURCE.replace("fuel: 7, ", "fuel: 90, ")).unwrap();
        assert_eq!(base, key_of(&tight, &run_of(&tight), &lower, &[]), "caps");

        let mut renamed = run.clone();
        renamed
            .inputs
            .insert("docs".into(), vec!["g1".into(), "g2".into()]);
        let same = key_of(&p, &renamed, &caps(), &[("g1", "f1"), ("g2", "f2")]);
        assert_eq!(base, same, "the same content under other file ids");
    }

    #[test]
    fn a_step_with_cache_false_has_no_key() {
        let p = calimero_pipeline::compile(
            &SOURCE.replace("a: { method: digest,", "a: { method: digest, cache: false,"),
        )
        .unwrap();
        let decided = cplan(
            &p,
            &run_of(&p),
            &caps(),
            10,
            &BTreeMap::new(),
            &HashSet::new(),
        );
        assert!(start_of(&decided, "a").cache_key.is_none());
    }

    #[test]
    fn hits_go_in_cached_and_misses_in_runs() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 9 }\n");
        let run = fan_run(&p, 4);
        let all = cplan(&p, &run, &caps(), 10, &BTreeMap::new(), &HashSet::new());
        let (runs, _) = started(&all, "each");
        let hits: HashSet<String> = [0, 2]
            .iter()
            .map(|i| runs[*i].cache_key.clone().unwrap())
            .collect();
        let decided = cplan(&p, &run, &caps(), 10, &BTreeMap::new(), &hits);
        let Some((_, StepVerdict::Start { runs, cached, .. })) = decided.first() else {
            panic!("{decided:?}");
        };
        let fresh: Vec<&str> = runs.iter().map(|r| r.run.as_str()).collect();
        assert_eq!(fresh, ["r.each.1", "r.each.3"]);
        let hit: Vec<u32> = cached.iter().map(|c| c.index).collect();
        assert_eq!(hit, [0, 2]);
    }

    #[test]
    fn hits_cost_no_room_and_a_wave_ends_at_the_first_miss_past_it() {
        let p = fan_pipeline("  each: { method: digest, forEach: inputs.docs, maxItems: 9 }\n");
        let run = fan_run(&p, 4);
        let all = cplan(&p, &run, &caps(), 10, &BTreeMap::new(), &HashSet::new());
        let (runs, _) = started(&all, "each");
        let hits: HashSet<String> = [0, 1, 3]
            .iter()
            .map(|i| runs[*i].cache_key.clone().unwrap())
            .collect();
        let decided = cplan(&p, &run, &caps(), 0, &BTreeMap::new(), &hits);
        let Some((_, StepVerdict::Start { runs, cached, .. })) = decided.first() else {
            panic!("{decided:?}");
        };
        assert!(runs.is_empty());
        assert_eq!(
            cached.len(),
            2,
            "indices 0 and 1, then the miss at 2 ends the wave"
        );
        let none = cplan(
            &p,
            &fan_run(&p, 4),
            &caps(),
            0,
            &BTreeMap::new(),
            &HashSet::new(),
        );
        assert!(none.is_empty(), "no hit and no room decides nothing");
    }

    const MODULE_SOURCE: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: m
steps:
  a: { module: pdf@1, method: digest }
  b: { method: digest, needs: [a] }
";

    #[test]
    fn a_run_with_no_component_of_its_own_runs_only_steps_that_name_a_module() {
        let p = calimero_pipeline::compile(MODULE_SOURCE).unwrap();
        let mut run = run_of(&p);
        run.compute_bundle = NO_OWN_COMPUTE.to_owned();
        run.modules = BTreeMap::from([("pdf@1".to_owned(), "module-v1".to_owned())]);
        assert_eq!(super::bundle_of(&p, &run, &p.steps["a"]), Ok("module-v1"));
        assert_eq!(
            super::bundle_of(&p, &run, &p.steps["b"]),
            Err("UNKNOWN_MODULE"),
            "`self` is no component here"
        );
        let own = p.steps["a"].clone();
        let own = Step {
            module: Some(SELF_MODULE.to_owned()),
            ..own
        };
        assert_eq!(super::bundle_of(&p, &run, &own), Err("UNKNOWN_MODULE"));
    }

    #[test]
    fn a_module_step_runs_in_the_pinned_component_with_its_caps() {
        let p = calimero_pipeline::compile(MODULE_SOURCE).unwrap();
        let mut run = run_of(&p);
        run.modules = BTreeMap::from([("pdf@1".to_owned(), "module-v1".to_owned())]);
        let small = Caps {
            fuel: 7,
            memory_mib: 8,
            wall_secs: 9,
        };
        let mut by_bundle = BundleCaps::from([
            (run.compute_bundle.clone(), Arc::new(caps())),
            (
                "module-v1".to_owned(),
                Arc::new(BTreeMap::from([("digest".to_owned(), small)])),
            ),
        ]);
        let view = CacheView {
            sha: &|id| Some(id.to_owned()),
            hit: &|_| false,
            secrets: &[0; 32],
        };
        let decided = super::plan(
            &p,
            &run,
            &by_bundle,
            (10, &mut QueueRoom::of(10)),
            &view,
            &mut Builds::new(),
        );
        let a = start_of(&decided, "a");
        assert_eq!(a.compute_bundle.as_deref(), Some("module-v1"));
        assert_eq!(a.caps.fuel, 7, "the module's caps, not the package's");

        set(&mut run, "a", StepStatus::Succeeded);
        let b = start_of(
            &super::plan(
                &p,
                &run,
                &by_bundle,
                (10, &mut QueueRoom::of(10)),
                &view,
                &mut Builds::new(),
            ),
            "b",
        );
        assert_eq!(b.compute_bundle, None, "`self` is the run's own component");

        // A run that pinned no such module fails the step; one whose component is unknown too.
        run.modules.clear();
        set(&mut run, "a", StepStatus::Pending);
        let decided = super::plan(
            &p,
            &run,
            &by_bundle,
            (10, &mut QueueRoom::of(10)),
            &view,
            &mut Builds::new(),
        );
        assert_eq!(failure(&decided, "a"), "UNKNOWN_MODULE");
        run.modules = BTreeMap::from([("pdf@1".to_owned(), "module-v1".to_owned())]);
        let _gone = by_bundle.remove("module-v1");
        let decided = super::plan(
            &p,
            &run,
            &by_bundle,
            (10, &mut QueueRoom::of(10)),
            &view,
            &mut Builds::new(),
        );
        assert_eq!(failure(&decided, "a"), "UNKNOWN_METHOD");
    }

    #[test]
    fn a_step_built_from_an_unreadable_earlier_step_fails_with_a_stable_reason() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        set(&mut run, "a", StepStatus::Succeeded);
        run.steps.get_mut("a").unwrap().items_unreadable = true;
        assert_eq!(
            failure(&plan(&p, &run, &caps(), 10), "b"),
            "ITEMS_UNREADABLE"
        );
    }

    #[test]
    fn only_the_steps_that_open_steps_refer_to_need_their_item_rows() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        set(&mut run, "a", StepStatus::Succeeded);
        let want = |run: &PipelineRun| {
            steps_named(&p, run, &Builds::new())
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert_eq!(want(&run), ["a"], "b is pending and names a");
        for name in ["b", "c", "d"] {
            set(&mut run, name, StepStatus::Succeeded);
        }
        assert!(want(&run).is_empty(), "nothing is open");
    }

    #[test]
    fn a_counters_only_view_has_no_per_run_arrays() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        run.steps.get_mut("a").unwrap().cached_items = 2;
        let shown = run_json(&run, true, false, None);
        let a = shown["steps"]["a"].as_object().unwrap();
        for gone in ["runs", "outputs", "result", "results", "started"] {
            assert!(!a.contains_key(gone), "{gone}");
        }
        assert_eq!(a["cachedItems"], json!(2));
        let full = run_json(&run, true, true, None);
        assert_eq!(full["steps"]["a"]["runs"], json!([]));
        assert_eq!(full["steps"]["a"]["outputs"], json!([]));
    }

    #[test]
    fn a_step_the_run_does_not_hand_out_shows_no_result() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        for name in ["a", "b"] {
            let step = run.steps.get_mut(name).unwrap();
            step.run_results = BTreeMap::from([(0, Bytes(b"\"kept\"".to_vec()))]);
        }
        let shown = |run: &PipelineRun, step: &str| {
            let v = run_json(run, true, true, None);
            (
                v["steps"][step]["result"].clone(),
                v["steps"][step]["results"].clone(),
            )
        };
        assert_eq!(shown(&run, "a").0, json!("kept"), "an earlier run's view");
        run.final_steps = Some(BTreeSet::from(["b".to_owned()]));
        assert_eq!(shown(&run, "a"), (Value::Null, Value::Null));
        assert_eq!(shown(&run, "b").0, json!("kept"));
    }

    /// A secret param is shown as a keyed hash that changes with the key, the run and the value;
    /// the others as given, and the node's own read gets the value.
    #[test]
    fn a_secret_param_is_shown_only_as_a_keyed_hash() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let mut run = run_of(&p);
        run.params = BTreeMap::from([
            ("limit".to_owned(), json!(3)),
            ("salt".to_owned(), json!("hunter2")),
        ]);
        run.secret_params = BTreeSet::from(["salt".to_owned()]);
        let hash = |run: &PipelineRun, key: &[u8; 32]| {
            let shown = run_json(run, true, true, Some(("app", key)));
            assert_eq!(shown["params"]["limit"], json!(3), "{shown}");
            assert!(!shown.to_string().contains("hunter2"), "{shown}");
            assert_eq!(shown["secretParams"], json!(["salt"]), "{shown}");
            shown["params"]["salt"]["hmacSha256"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let first = hash(&run, &[1; 32]);
        assert_eq!(first.len(), 64);
        assert_eq!(hash(&run, &[1; 32]), first, "the same for every reader");
        assert_ne!(hash(&run, &[2; 32]), first, "another cluster's key");
        let mut other = run.clone();
        other.id = "r2".into();
        assert_ne!(hash(&other, &[1; 32]), first, "another run");
        let _prev = other.params.insert("salt".to_owned(), json!("hunter3"));
        other.id = run.id.clone();
        assert_ne!(hash(&other, &[1; 32]), first, "another value");
        assert_eq!(
            run_json(&run, true, true, None)["params"]["salt"],
            "hunter2"
        );
    }

    /// A run with secret params keys its step args before its cache key hashes them, so the shown
    /// key cannot test a guess; a run without stays on the plain key.
    #[test]
    fn a_run_with_secret_params_keys_its_step_cache_key() {
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        let step = &p.steps["b"];
        let mut run = run_of(&p);
        let key_under = |run: &PipelineRun, secrets: &[u8; 32]| {
            let view = CacheView {
                sha: &|_| Some("ab".to_owned()),
                hit: &|_| false,
                secrets,
            };
            step_key(
                "bundle",
                run,
                step,
                b"{\"salt\":1}",
                &["f".to_owned()],
                &view,
            )
            .unwrap()
        };
        let plain = cache_key("bundle", "echo", b"{\"salt\":1}", &["ab".to_owned()]).unwrap();
        assert_eq!(key_under(&run, &[1; 32]), plain);
        run.secret_params = BTreeSet::from(["limit".to_owned()]);
        let keyed = key_under(&run, &[1; 32]);
        assert_ne!(keyed, plain);
        assert_eq!(
            key_under(&run, &[1; 32]),
            keyed,
            "the same args hit the same entry"
        );
        assert_ne!(key_under(&run, &[2; 32]), keyed);
    }

    /// A run with every optional field set, for the answer's type to read.
    fn full_run(p: &Pipeline) -> PipelineRun {
        let mut run = run_of(p);
        run.key = Some("k".into());
        run.modules = BTreeMap::from([("pdf@1".to_owned(), "module-v1".to_owned())]);
        run.input_files = BTreeMap::from([("f1".to_owned(), file_ref("f1"))]);
        run.cost = Some(CostCap {
            max_cost: 9,
            price_version: 1,
            table: calimero_pipeline::PriceTable {
                version: 1,
                fuel_per_vcpu_second: 1,
                vcpu_second: 1,
                gib_second: 1,
                connector_gib: 1,
                storage_gib_month: 1,
                egress_gib: 1,
            },
            worst_case: 9,
        });
        run.cost_so_far = 3;
        run.retry_of = Some("q".into());
        run.limits = BTreeMap::from([("a".to_owned(), Limits::default())]);
        run.params = BTreeMap::from([("limit".to_owned(), json!(3))]);
        run.secret_params = BTreeSet::from(["limit".to_owned()]);
        run.end_ts_ms = Some(5);
        let step = run.steps.get_mut("a").unwrap();
        step.status = StepStatus::Succeeded;
        step.runs = vec!["r0".into()];
        step.run_outputs = BTreeMap::from([(0, vec![file_ref("o")])]);
        step.run_results = BTreeMap::from([(0, Bytes(b"{}".to_vec()))]);
        step.cached_count = 1;
        step.cached_keys = BTreeMap::from([(0, "k".to_owned())]);
        step.cost = 2;
        step.capped = true;
        step.legacy_items = 1;
        run
    }

    fn file_ref(id: &str) -> crate::component::RunInputRef {
        crate::component::RunInputRef {
            id: id.into(),
            size: 1,
            sha256: "ab".into(),
        }
    }

    #[test]
    fn a_run_as_served_is_what_the_document_describes() {
        use crate::api::pipelines::PipelineRunView;
        let p = calimero_pipeline::compile(SOURCE).unwrap();
        for run in [run_of(&p), full_run(&p)] {
            for (files, items) in [(true, true), (true, false), (false, true), (false, false)] {
                let served = run_json(&run, files, items, Some(("app", &[1; 32])));
                if let Err(e) = serde_json::from_value::<PipelineRunView>(served.clone()) {
                    panic!("files={files} items={items}: {e}\n{served}");
                }
            }
        }
    }

    fn running_fan_out(docs: usize) -> (Pipeline, PipelineRun) {
        let p = fan_pipeline(
            "  each: { method: digest, forEach: inputs.docs, maxItems: 20, maxParallel: 3 }\n",
        );
        let run = fan_run(&p, docs);
        (p, run)
    }

    fn start_each(p: &Pipeline, run: &mut PipelineRun, builds: &mut Builds) {
        let (first, fan) = started(&plan_with(p, run, 10, builds), "each");
        let step = run.steps.get_mut("each").unwrap();
        step.status = StepStatus::Running;
        step.fan = fan;
        step.started = u32::try_from(first.len()).unwrap();
        step.finished = step.started;
    }

    #[test]
    fn a_running_fan_out_cuts_its_next_wave_from_its_build_not_from_its_items() {
        let (p, mut run) = running_fan_out(10);
        let mut builds = Builds::new();
        start_each(&p, &mut run, &mut builds);
        run.inputs.insert("docs".into(), Vec::new());
        let decided = plan_with(&p, &run, 10, &mut builds);
        let StepVerdict::More { runs, .. } = &decided[0].1 else {
            panic!("{decided:?}")
        };
        assert_eq!(runs[0].run, "r.each.3");
        assert_eq!(runs[0].inputs, ["d3"], "an item the build kept");
        assert!(
            plan_with(&p, &run, 10, &mut Builds::new()).is_empty(),
            "without the build the items are resolved again, and there are none"
        );
    }

    const EACH_OVER_A: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: demo
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs] }
  each: { method: echo, forEach: a.outputs, maxItems: 9 }
";

    fn each_running_over_a() -> (Pipeline, PipelineRun) {
        let p = calimero_pipeline::compile(EACH_OVER_A).unwrap();
        let mut run = run_of(&p);
        set(&mut run, "a", StepStatus::Succeeded);
        let each = run.steps.get_mut("each").unwrap();
        each.status = StepStatus::Running;
        each.fan.total = 5;
        each.started = 2;
        each.finished = 2;
        (p, run)
    }

    #[test]
    fn a_built_fan_out_needs_no_item_rows_of_the_steps_it_refers_to() {
        let (p, run) = each_running_over_a();
        let want = |b: &Builds| steps_named(&p, &run, b).into_iter().collect::<Vec<_>>();
        assert_eq!(want(&Builds::new()), ["a"], "not built: its items are read");
        let built = Builds::from([("each".to_owned(), Arc::new(Vec::new()))]);
        assert!(want(&built).is_empty(), "built: no row is read");
    }

    #[test]
    fn a_running_fan_out_whose_items_cannot_be_read_fails_with_a_stable_reason() {
        let (p, mut run) = each_running_over_a();
        run.steps.get_mut("a").unwrap().items_unreadable = true;
        assert_eq!(
            failure(&plan(&p, &run, &caps(), 10), "each"),
            "ITEMS_UNREADABLE"
        );
    }
}
