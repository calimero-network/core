//! Pipeline runs in a component app's state: the record of each run and the three entries that
//! move it (`pipelineStart`, `pipelineStep`, `pipelineCancel`), plus how a finished compute run
//! settles its step.
//!
//! Every rule is judged on the record and the entry alone, so all replicas agree. The leader
//! decides what a step does and logs it; apply only checks it still may. The first decision for a
//! step wins, so a leader that proposes again after a change of leader changes nothing. Step runs
//! are ordinary compute runs (`RunRecord::pipeline` links them back); their ids are fixed by the
//! pipeline run, step and index, so a repeated start can never make a second run.

use std::collections::{BTreeMap, BTreeSet};

use calimero_app_host as host;
use calimero_collections::encoding::key::KeyPart;
use calimero_log::{Bytes, StateTx};
use calimero_pipeline::{priced_cost, run_cost, Caps, Limits, PriceTable};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::run_scope::RunScopeGrant;
use super::runs::{
    FailedReason, FinalOutcome, PipelineLink, RunCaps, RunInputRef, RunRecord, RunState,
};
use super::step_cache::{CacheEntry, CachedRun, MAX_CACHED_PER_DECISION};
use super::tables::AppTables;
use super::{host_answer, parse_hex32, Applied, FileMark};
use crate::app::AppMachine;
use crate::types::Caller;

/// Pipeline runs per app that are running at once.
pub const MAX_ACTIVE_PIPELINE_RUNS: usize = 8;
/// Finished pipeline runs whose records are kept, oldest dropped first.
pub const FINISHED_PIPELINE_RUNS_KEPT: usize = 64;
/// How long after a run ends its inputs stay held, so a retry can use them.
pub const INPUT_RETRY_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
/// Days a run's final outputs stay held after it ends, until the app's setting says otherwise.
pub const DEFAULT_RESULT_DAYS: u32 = 7;
/// The fewest and most days the app's setting may name.
pub const RESULT_DAYS_RANGE: std::ops::RangeInclusive<u32> = 1..=90;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// The least time between two sweeps of an app.
pub const SWEEP_EVERY_MS: u64 = 15 * 60 * 1000;
/// The most of one run's result a record keeps.
pub const MAX_STEP_RESULT_BYTES: usize = 64 * 1024;
/// The most results a step keeps in all; past it a reference to `<step>.results` fails.
pub const MAX_STEP_RESULTS_BYTES: usize = 1024 * 1024;
/// Compute runs one step may have in all, at one item each.
pub const MAX_STEP_TOTAL_RUNS: usize = calimero_pipeline::MAX_ITEMS as usize;
/// Compute runs one step decision may start.
pub const MAX_STEP_RUNS: usize = host::MAX_ACTIVE_RUNS;
/// The longest pipeline run id, step name or reason an entry may carry.
const MAX_NAME_BYTES: usize = 128;

pub const TOO_MANY_PIPELINE_RUNS: &str = "TOO_MANY_PIPELINE_RUNS";
pub const TOO_MANY_FAILURES: &str = "TOO_MANY_FAILURES";
pub const NO_ROOM: &str = "NO_ROOM";
pub const COST_CAP: &str = "COST_CAP";
pub const BUDGET_EXHAUSTED: &str = "BUDGET_EXHAUSTED";
pub const BUDGET_NOT_ACTIVE: &str = "a usage budget needs the cluster version that carries it";
pub(super) const KNOWN: &str = "the pipeline run exists";
pub const KEY_TAKEN: &str = "the idempotency key started another pipeline run";
pub(super) const BAD_START: &str = "the pipeline run is not well formed";
pub const INPUT_NOT_HELD: &str = "an input is not a file the app holds";
pub(super) const NOT_RUNNING: &str = "the pipeline run is not running";
pub(super) const NO_SUCH_STEP: &str = "the pipeline run has no such step";
pub(super) const DECIDED: &str = "the step was decided already";
pub(super) const CANCELLING: &str = "the pipeline run is being cancelled";
pub(super) const NOT_FAN_OUT: &str = "the step is not a running fan-out with runs left";
pub(super) const NOT_NEXT: &str = "the runs are not the step's next ones";
pub(super) const STEP_STOPPING: &str = "the step is ending and starts no more runs";
pub(super) const CACHE_GONE: &str = "a cached run's entry or outputs are gone";

/// Where a pipeline run is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PipelineState {
    Running,
    Succeeded,
    /// Every step succeeded or was skipped and some fan-out step tolerated failed items.
    SucceededWithFailures,
    Failed,
    Cancelled,
}

/// Where a step is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepStatus {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    UpstreamFailed,
    Cancelled,
}

impl StepStatus {
    /// Whether the step will not change again.
    #[must_use]
    pub const fn is_settled(self) -> bool {
        !matches!(self, Self::Pending | Self::Running)
    }

    /// Whether the steps that need this one may run.
    #[must_use]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Succeeded | Self::Skipped)
    }
}

/// One step of a pipeline run; the default is a step that has not started.
///
/// It reads either shape: this one, or the one 1.0.0-rc.19 wrote, which kept each run's outputs,
/// results and cache keys in the record and had no `started` (`StepStateRepr`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "StepStateRepr")]
pub struct StepState {
    pub status: StepStatus,
    /// How many runs the step started so far, cached ones included.
    pub started: u32,
    /// The ids of the compute runs the step started, in index order. Read from `started`, never
    /// stored: apply leaves it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<String>,
    /// The files each run made by run index, pinned until the pipeline run's record is dropped.
    /// Read from the step's item rows, never stored.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub run_outputs: BTreeMap<u32, Vec<RunInputRef>>,
    /// What each run returned by run index, each at most [`MAX_STEP_RESULT_BYTES`]. Read from the
    /// step's item rows, never stored.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub run_results: BTreeMap<u32, Bytes>,
    /// Set when reading the item rows found one missing or unreadable; the step's data is then
    /// partial and nothing may be built from it. Never stored.
    #[serde(skip)]
    pub items_unreadable: bool,
    /// What `run_results` holds in all, bounded by [`MAX_STEP_RESULTS_BYTES`].
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub results_bytes: u32,
    /// Set once the results passed [`MAX_STEP_RESULTS_BYTES`]; none are kept then.
    pub results_too_large: bool,
    pub reason: Option<String>,
    /// How many runs the step will have, and how its items map onto them; zero before it starts.
    pub fan: FanOut,
    /// Runs of the step that have ended.
    pub finished: u32,
    /// Items of the runs that failed or were cancelled.
    pub failed_items: u32,
    /// Runs answered from the step cache, which started no compute run, and the items they carry.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub cached_count: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub cached_items: u32,
    /// The step cache key each cached run was answered under, by run index. Read from the step's
    /// item rows, never stored.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cached_keys: BTreeMap<u32, String>,
    /// What the step's finished runs used, priced by the run's table; zero without a cost cap.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cost: u64,
    /// The worst case of one run of the step, which each of its active runs holds back.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub run_cost: u64,
    /// Set when the cost cap stopped the step from starting more runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub capped: bool,
    /// Runs that had finished when a record in the earlier shape was read: they have no item
    /// row, their data is the record's own (`run_outputs`, `run_results`, `cached_keys`, kept
    /// as stored), so they count as found when the rows are read. Zero for a record this shape
    /// wrote.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub legacy_items: u32,
}

/// What a step record may hold on the wire or on disk: this release's shape, or the earlier one
/// (no `started`; the run ids in `runs`, cached runs in `cachedRuns`, every run's data inline).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StepStateRepr {
    status: StepStatus,
    #[serde(default)]
    started: Option<u32>,
    #[serde(default)]
    runs: Vec<String>,
    #[serde(default)]
    run_outputs: BTreeMap<u32, Vec<RunInputRef>>,
    #[serde(default)]
    run_results: BTreeMap<u32, Bytes>,
    #[serde(default)]
    results_bytes: u32,
    #[serde(default)]
    results_too_large: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    fan: FanOut,
    #[serde(default)]
    finished: u32,
    #[serde(default)]
    failed_items: u32,
    #[serde(default)]
    cached_count: u32,
    #[serde(default)]
    cached_items: u32,
    #[serde(default)]
    cached_runs: BTreeSet<u32>,
    #[serde(default)]
    cached_keys: BTreeMap<u32, String>,
    #[serde(default)]
    cost: u64,
    #[serde(default)]
    run_cost: u64,
    #[serde(default)]
    capped: bool,
    #[serde(default)]
    legacy_items: u32,
}

impl From<StepStateRepr> for StepState {
    fn from(r: StepStateRepr) -> Self {
        let mut step = Self {
            status: r.status,
            started: r.started.unwrap_or(0),
            runs: r.runs,
            run_outputs: r.run_outputs,
            run_results: r.run_results,
            items_unreadable: false,
            results_bytes: r.results_bytes,
            results_too_large: r.results_too_large,
            reason: r.reason,
            fan: r.fan,
            finished: r.finished,
            failed_items: r.failed_items,
            cached_count: r.cached_count,
            cached_items: r.cached_items,
            cached_keys: r.cached_keys,
            cost: r.cost,
            run_cost: r.run_cost,
            capped: r.capped,
            legacy_items: r.legacy_items,
        };
        if r.started.is_none() {
            // The earlier shape: `runs` named every run started, cached ones included, and the
            // finished runs' data is in the record, with no item rows.
            step.started = u32::try_from(step.runs.len()).unwrap_or(u32::MAX);
            step.cached_count = u32::try_from(r.cached_runs.len()).unwrap_or(u32::MAX);
            step.cached_items = r.cached_runs.iter().map(|i| step.items_of(*i)).sum();
            let held: usize = step.run_results.values().map(|b| b.0.len()).sum();
            step.results_bytes = u32::try_from(held).unwrap_or(u32::MAX);
            step.legacy_items = step.finished;
        }
        step
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

impl StepState {
    /// Whether the step finished with every one of its runs answered from the cache.
    #[must_use]
    pub fn is_cached(&self) -> bool {
        self.status == StepStatus::Succeeded
            && self.cached_count > 0
            && self.cached_count == self.fan.total
    }

    /// The files the step's runs made, in item order.
    pub fn outputs(&self) -> impl Iterator<Item = &RunInputRef> {
        self.run_outputs.values().flatten()
    }

    /// The result of a single-run step.
    #[must_use]
    pub fn result(&self) -> Option<&Bytes> {
        self.run_results.get(&0)
    }

    /// Reads the step's runs, outputs, results and cached keys back from its item rows. Every run
    /// that finished has a row, so it stops once it found `finished` of them and flags the step
    /// when a row is unreadable or fewer exist.
    fn fill(&mut self, run: &str, name: &str, items: impl IntoIterator<Item = (u32, ItemRow)>) {
        self.runs = (0..self.started as usize)
            .map(|i| run_id(run, name, i))
            .collect();
        let mut found = self.legacy_items;
        for (index, item) in items {
            if index >= self.started {
                continue;
            }
            found += 1;
            if let Some(key) = item.cached_key {
                let _prev = self.cached_keys.insert(index, key);
            }
            if !item.outputs.is_empty() {
                let _prev = self.run_outputs.insert(index, item.outputs);
            }
            if let (Some(result), false) = (item.result, self.results_too_large) {
                let _prev = self.run_results.insert(index, result);
            }
        }
        self.items_unreadable = found != self.finished;
    }

    /// Items the run at `index` carries.
    #[must_use]
    pub fn items_of(&self, index: u32) -> u32 {
        let FanOut { items, batch, .. } = self.fan;
        items.saturating_sub(index.saturating_mul(batch)).min(batch)
    }
}

/// The shape of a started step: `total` runs carrying `items` items `batch` at a time, of which
/// `allowed` may fail. A step that is not a fan-out is one run of one item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FanOut {
    pub total: u32,
    pub items: u32,
    pub batch: u32,
    pub allowed: u32,
}

impl FanOut {
    /// One run of one item.
    pub const SINGLE: Self = Self {
        total: 1,
        items: 1,
        batch: 1,
        allowed: 0,
    };

    fn well_formed(&self) -> bool {
        let batch = u64::from(self.batch);
        self.batch >= 1
            && self.total >= 1
            && self.total as usize <= MAX_STEP_TOTAL_RUNS
            && u64::from(self.items) <= batch * u64::from(self.total)
            && u64::from(self.items) > batch * (u64::from(self.total) - 1)
            && self.allowed <= self.items
    }
}

/// What a step keeps of one run that made something, a row of the app table `stepItems`
/// (`super::tables::StepItems`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemRow {
    /// The step cache key the run was answered under; none for a run that ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cached_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    outputs: Vec<RunInputRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Bytes>,
}

/// Fuel and wall time, the units a run's budget is counted in. Wall time is the total of the
/// jobs' own (a job's cap is whole seconds), not the clock's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Units {
    pub fuel: u64,
    pub wall_ms: u64,
}

impl Units {
    /// What a job with `caps` may use at most.
    #[must_use]
    pub fn of(caps: RunCaps) -> Self {
        Self {
            fuel: caps.fuel,
            wall_ms: u64::from(caps.wall_secs) * 1000,
        }
    }

    #[must_use]
    pub fn plus(self, o: Self) -> Self {
        Self {
            fuel: self.fuel.saturating_add(o.fuel),
            wall_ms: self.wall_ms.saturating_add(o.wall_ms),
        }
    }

    #[must_use]
    pub fn minus(self, o: Self) -> Self {
        Self {
            fuel: self.fuel.saturating_sub(o.fuel),
            wall_ms: self.wall_ms.saturating_sub(o.wall_ms),
        }
    }

    #[must_use]
    pub fn times(self, n: u32) -> Self {
        Self {
            fuel: self.fuel.saturating_mul(u64::from(n)),
            wall_ms: self.wall_ms.saturating_mul(u64::from(n)),
        }
    }

    /// Whether `self` has at least as much of both as `need`.
    #[must_use]
    pub fn covers(self, need: Self) -> bool {
        self.fuel >= need.fuel && self.wall_ms >= need.wall_ms
    }

    fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    /// As the run view shows it: decimal strings.
    #[must_use]
    pub fn view(self) -> Value {
        serde_json::json!({ "fuel": self.fuel.to_string(), "wallMs": self.wall_ms.to_string() })
    }

    /// What `view` wrote.
    #[must_use]
    pub fn from_view(v: &Value) -> Option<Self> {
        let n = |k: &str| v[k].as_str()?.parse().ok();
        Some(Self {
            fuel: n("fuel")?,
            wall_ms: n("wallMs")?,
        })
    }
}

/// The usage budget of a run: the most its jobs may use in all, and what the pipeline could use
/// at its caps, saturated; the budget does not refuse a run whose worst case is above it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCap {
    pub max_usage: Units,
    pub worst_case: Units,
}

/// The cost cap of a run started before `Feature::PipelineUsageBudget`: what the caller allowed,
/// and the price table the run was admitted under, copied so apply never reads system state. Read
/// only: a run starts under a [`UsageCap`] now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostCap {
    pub max_cost: u64,
    pub price_version: u64,
    pub table: PriceTable,
    /// The most the pipeline can cost under `table`, saturated; the cap does not refuse a run over it.
    pub worst_case: u64,
}

impl CostCap {
    /// The worst case of one run with `caps`, saturated.
    #[must_use]
    pub fn unit(&self, caps: RunCaps) -> u64 {
        let cost = run_cost(caps.fuel, caps.memory_mib, caps.wall_secs, &self.table);
        u64::try_from(cost).unwrap_or(u64::MAX)
    }
}

/// Which holds of a run were released: a run that carries it, with its `final_steps`, follows the
/// [file retention rules](https://calimero-network.github.io/core/protocol/compute-actions/#file-retention),
/// one that does not holds everything until its record is dropped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Retention {
    /// Set once the inputs' holds were released.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inputs_released: bool,
    /// Set once the holds on the other steps' outputs were released.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub intermediates_released: bool,
    /// Set once the holds on the final outputs were released.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub finals_released: bool,
    /// The run scopes the run holds until its inputs are released or its record is dropped
    /// ([`super::run_scope`]); on the record only.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub run_scopes: BTreeSet<String>,
}

/// The record of one pipeline run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineRun {
    pub id: String,
    pub pipeline: String,
    /// The package release the run started under.
    pub version: String,
    /// Hex SHA-256 of the pipeline's canonical JSON, which the leader loads by this hash.
    pub hash: String,
    /// The compute component of that release, fixed at start.
    pub compute_bundle: String,
    /// The compute component of each other package's module the pipeline names, by the name as
    /// written, fixed at start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub modules: BTreeMap<String, String>,
    pub owner: String,
    /// Input name to file ids.
    pub inputs: BTreeMap<String, Vec<String>>,
    /// Each input file as the app held it at start, by file id, for the receipt.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_files: BTreeMap<String, RunInputRef>,
    pub params: BTreeMap<String, Value>,
    pub caller: Caller,
    pub payer: String,
    pub start_ts_ms: u64,
    pub state: PipelineState,
    pub cancel_requested: bool,
    /// The pipeline's `failFast`: the first failed step stops the run.
    #[serde(default)]
    pub fail_fast: bool,
    /// Set when a failed step stopped a fail-fast run; no step starts or runs more then.
    #[serde(default)]
    pub stopping: bool,
    pub steps: BTreeMap<String, StepState>,
    pub end_ts_ms: Option<u64>,
    /// The cost cap a run that started before `Feature::PipelineUsageBudget` has, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostCap>,
    /// What the finished runs of all steps used, priced.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cost_so_far: u64,
    /// The usage budget the run started with, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageCap>,
    /// What the jobs that ended charged against the budget.
    #[serde(default, skip_serializing_if = "Units::is_zero")]
    pub usage_so_far: Units,
    /// What the jobs still running were granted, which they give back as they end.
    #[serde(default, skip_serializing_if = "Units::is_zero")]
    pub usage_held: Units,
    /// The run this one retries, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<String>,
    /// Per-step limits a retry raised; each replaces the same field of the pipeline's own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub limits: BTreeMap<String, Limits>,
    /// The hash of the idempotency key that started it (the app table `pipelineKeys`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The params the pipeline declares `secret`, shown only as a keyed hash.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub secret_params: BTreeSet<String>,
    /// The steps whose outputs the run hands out; none for a run that started before
    /// `Feature::FinalOutputsOnly`, whose files are not held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_steps: Option<BTreeSet<String>>,
    /// The files counted as this run's final outputs (`FileSeal::final_refs`), once per
    /// occurrence, so dropping the record releases exactly what it counted.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub final_files: BTreeMap<String, u32>,
    /// How its files are released; none holds them until the record is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
}

impl PipelineRun {
    /// Whether the run's `outputs` name `step`.
    pub(super) fn is_final(&self, step: &str) -> bool {
        self.final_steps.as_ref().is_some_and(|f| f.contains(step))
    }

    /// What the run may already owe: its finished runs' usage plus the worst case of every active
    /// run of a running step.
    #[must_use]
    pub fn committed_cost(&self) -> u128 {
        self.steps
            .values()
            .map(|s| {
                let active = if s.status == StepStatus::Running {
                    u128::from(s.started.saturating_sub(s.finished))
                } else {
                    0
                };
                u128::from(s.cost) + active * u128::from(s.run_cost)
            })
            .sum()
    }

    /// Whether starting `runs` would take the committed cost past the cap.
    #[must_use]
    pub fn over_cap(&self, runs: &[StepRun]) -> bool {
        let Some(cap) = &self.cost else { return false };
        let new: u128 = runs.iter().map(|r| u128::from(cap.unit(r.caps))).sum();
        self.committed_cost() + new > u128::from(cap.max_cost)
    }

    /// What the budget still has to grant: less what ended jobs used and running jobs hold.
    #[must_use]
    pub fn usage_left(&self) -> Option<Units> {
        let cap = self.usage?;
        Some(
            cap.max_usage
                .minus(self.usage_so_far)
                .minus(self.usage_held),
        )
    }

    /// Whether `runs`, with the caps the leader granted them, would take more than the budget
    /// has left, or hold a job that could not run.
    #[must_use]
    pub fn over_usage(&self, runs: &[StepRun]) -> bool {
        let Some(left) = self.usage_left() else {
            return false;
        };
        let granted = runs
            .iter()
            .fold(Units::default(), |sum, r| sum.plus(Units::of(r.caps)));
        runs.iter()
            .any(|r| r.caps.fuel == 0 || r.caps.wall_secs == 0)
            || !left.covers(granted)
    }

    /// Takes the caps of `runs`, once started, out of what the budget has left.
    fn hold(&mut self, runs: &[StepRun]) {
        if self.usage.is_some() {
            let granted = runs
                .iter()
                .fold(Units::default(), |sum, r| sum.plus(Units::of(r.caps)));
            self.usage_held = self.usage_held.plus(granted);
        }
    }

    /// A job that was granted `granted` ended having used `charged` of it.
    fn release(&mut self, granted: Units, charged: Units) {
        self.usage_held = self.usage_held.minus(granted);
        self.usage_so_far = self.usage_so_far.plus(charged);
    }

    /// Holds back the worst case of `step`'s runs, once started.
    fn reserve(&mut self, step: &str, runs: &[StepRun]) {
        let Some(cap) = self.cost else { return };
        let unit = runs.iter().map(|r| cap.unit(r.caps)).max().unwrap_or(0);
        if let Some(state) = self.steps.get_mut(step) {
            state.run_cost = state.run_cost.max(unit);
        }
    }
}

/// `pipelineStart`: a pipeline run begins. `steps` names every step, which start pending.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineStartEntry {
    pub id: String,
    pub pipeline: String,
    pub version: String,
    pub hash: String,
    pub compute_bundle: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub modules: BTreeMap<String, String>,
    pub owner: String,
    pub steps: Vec<String>,
    pub inputs: BTreeMap<String, Vec<String>>,
    pub params: BTreeMap<String, Value>,
    pub caller: Caller,
    pub payer: String,
    #[serde(default)]
    pub fail_fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostCap>,
    /// The run's usage budget; the leader writes it only once `Feature::PipelineUsageBudget` is
    /// logged and refuses a start that names one before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageCap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub limits: BTreeMap<String, Limits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub secret_params: BTreeSet<String>,
    /// The steps whose outputs the run hands out. The API names them; the leader keeps them only
    /// once `Feature::FinalOutputsOnly` is logged, so the logged entry carries none below it.
    /// Every other file the run reads or makes is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_steps: Option<BTreeSet<String>>,
    /// Set by the leader once the cluster brings `Feature::FileRetention`; read only for a run
    /// that has `final_steps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
    /// The run's own scope and the inputs moved into it, set by the leader once the cluster
    /// brings `Feature::RunScopedFiles`; only with `retention`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_scope: Option<RunScopeGrant>,
    /// The caller may name its own upload as an input even when a run also made the same bytes
    /// ([`crate::component::blobs::FileSeal::named_by`]), set by the leader once the cluster
    /// brings `Feature::OwnUploadsAsInputs`; an entry without it is judged by the earlier rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_uploads: bool,
    pub ts_ms: u64,
}

/// One compute run a step starts, as the leader built it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRun {
    pub run: String,
    pub method: String,
    pub args: Bytes,
    /// File ids of the app.
    pub inputs: Vec<String>,
    pub caps: RunCaps,
    /// The module's compute component when the step runs another package's; none is the run's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_bundle: Option<String>,
    /// The step cache key the leader made for this run; none when the step has `cache: false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_key: Option<String>,
    /// The pool the step names; none places the run by its memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
}

/// What the leader decided for a pending step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StepVerdict {
    /// The step's first wave of runs; `fan` says how many it will have in all.
    Start {
        runs: Vec<StepRun>,
        fan: FanOut,
        /// Runs answered from the step cache; with `runs` they cover the indices from 0.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cached: Vec<CachedRun>,
    },
    /// The next runs of a running fan-out step, from the first index it has not started.
    More {
        runs: Vec<StepRun>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cached: Vec<CachedRun>,
    },
    Skipped,
    UpstreamFailed,
    Cancelled,
    /// The step cannot be built; `reason` is a stable code.
    Failed {
        reason: String,
    },
}

/// `pipelineStep`: the decision for one step.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepDecisionEntry {
    pub run: String,
    pub step: String,
    pub decision: StepVerdict,
    pub ts_ms: u64,
}

/// `pipelineCancel`: stop the pipeline run.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineCancelEntry {
    pub run: String,
    pub ts_ms: u64,
}

fn name_fits(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME_BYTES && !name.contains(['.', '/'])
}

/// How many grants a job holds: one for its first attempt and one more for each retry.
fn grants_held(record: &RunRecord) -> u32 {
    u32::try_from(record.attempts.len())
        .unwrap_or(u32::MAX)
        .max(1)
}

/// What a job that ended charges against its run's budget, attempt by attempt, each cut to its
/// grant. Only the last attempt, and only when its final carries the job node's signed report
/// ([`super::runs::Final::carries_report`]: a job's own outcome, or a `timeout` whose job node signed that it
/// ran to its wall cap), is charged what it used: the fuel it reported, and the wall time the
/// logged entries put between its start and its end (the first starts at the grant, so it counts
/// the wait for a job node): `ReportUsage` has no wall figure, and the CPU time it does have is
/// not what a waiting job holds. Every other attempt is charged its whole grant of fuel and wall
/// time: one left behind by a retry, or a last one whose final carries no report (lost, the
/// leader's deadline or cancel, the quota, a final too large, the queue), may have run on its job
/// node to its caps whatever the record says, so parallel jobs never jointly pass the budget.
fn charged_usage(record: &RunRecord) -> Units {
    let granted = Units::of(record.caps);
    let Some(done) = &record.final_ else {
        return granted.times(grants_held(record));
    };
    let Some((last, earlier)) = record.attempts.split_last() else {
        // Never assigned: no job node ran it.
        return Units::default();
    };
    let charged = granted.times(u32::try_from(earlier.len()).unwrap_or(u32::MAX));
    if !done.carries_report() {
        return charged.plus(granted);
    }
    let from = if earlier.is_empty() {
        record.start_ts_ms.min(last.ts_ms)
    } else {
        last.ts_ms
    };
    charged.plus(Units {
        fuel: done.usage.fuel.min(granted.fuel),
        wall_ms: done.ts_ms.saturating_sub(from).min(granted.wall_ms),
    })
}

/// The reason a run that did not finish done gives its step.
fn failure_of(record: &RunRecord) -> Option<String> {
    let outcome = record.final_.as_ref().map(|f| f.outcome);
    match (record.state, outcome) {
        (RunState::Done, _) => None,
        (_, Some(FinalOutcome::Failed { reason })) => Some(reason_code(reason)),
        _ => Some("cancelled".to_owned()),
    }
}

/// `reason` as its wire name (kebab-case, as serde writes it): stored in replicated pipeline
/// state and proofs, so an exhaustive match, never a fallback that could be empty.
pub(super) fn reason_code(reason: FailedReason) -> String {
    match reason {
        FailedReason::Fuel => "fuel",
        FailedReason::Memory => "memory",
        FailedReason::Trap => "trap",
        FailedReason::AppError => "app-error",
        FailedReason::Integrity => "integrity",
        FailedReason::Cancelled => "cancelled",
        FailedReason::Lost => "lost",
        FailedReason::Refused => "refused",
        FailedReason::Timeout => "timeout",
        FailedReason::Quota => "quota",
        FailedReason::NotGranted => "not-granted",
        FailedReason::TooLarge => "too-large",
    }
    .to_owned()
}

impl AppMachine {
    /// The record of pipeline run `run`, active or among the last finished.
    #[must_use]
    pub fn pipeline_run(&self, run: &str) -> Option<PipelineRun> {
        let mut record = self.pipeline_head(run)?;
        self.fill_steps(&mut record, |_| true);
        Some(record)
    }

    /// The run a keyed start's key hash names while the app keeps the run.
    #[must_use]
    pub fn keyed_pipeline(&self, key: &str) -> Option<String> {
        self.state.component.tables.pipeline_keys().get(key)
    }

    /// The record without its steps' runs, outputs and results: counters and flags only.
    #[must_use]
    pub fn pipeline_head(&self, run: &str) -> Option<PipelineRun> {
        self.state.component.tables.pipelines().get(run)
    }

    /// Reads the item rows of the steps of `record` that `wanted` names into it.
    pub fn fill_steps(&self, record: &mut PipelineRun, wanted: impl Fn(&str) -> bool) {
        let tables = &self.state.component.tables;
        for (name, step) in record.steps.iter_mut().filter(|(n, _)| wanted(n)) {
            step.fill(&record.id, name, step_items(tables, &record.id, name));
            if step.items_unreadable {
                tracing::warn!(run = %record.id, step = %name, "a step's item rows are missing or unreadable");
            }
        }
    }

    /// The ids of the pipeline runs that are running, in order.
    #[must_use]
    pub fn active_pipelines(&self) -> Vec<String> {
        self.state
            .component
            .head
            .active_pipelines
            .iter()
            .cloned()
            .collect()
    }

    /// Up to `limit` pipeline runs, newest first, without their steps' item data.
    #[must_use]
    pub fn pipeline_runs_page(&self, limit: usize) -> Vec<PipelineRun> {
        let head = &self.state.component.head;
        let mut all: Vec<PipelineRun> = head
            .active_pipelines
            .iter()
            .chain(&head.finished_pipelines)
            .filter_map(|run| self.pipeline_head(run))
            .collect();
        all.sort_by(|a, b| (b.start_ts_ms, &b.id).cmp(&(a.start_ts_ms, &a.id)));
        all.truncate(limit);
        all
    }

    fn write_item(tables: &AppTables, run: &str, step: &str, index: u32, item: ItemRow) {
        let key = (run.to_owned(), step.to_owned(), index);
        let _new = tables.step_items().insert(key, item);
    }

    /// Deletes the item rows of `pipeline` and answers the files they pinned.
    fn drop_step_items(tables: &AppTables, pipeline: &PipelineRun) -> Vec<String> {
        let mut files = Vec::new();
        for (name, step) in &pipeline.steps {
            // Runs recorded in the earlier shape pinned their outputs from the record itself.
            files.extend(step.outputs().map(|o| o.id.clone()));
            let mut found = step.legacy_items;
            for (index, item) in step_items(tables, &pipeline.id, name) {
                found += 1;
                files.extend(item.outputs.into_iter().map(|o| o.id));
                let key = (pipeline.id.clone(), name.clone(), index);
                let _gone = tables.step_items().remove(&key);
            }
            if found != step.finished {
                tracing::warn!(run = %pipeline.id, step = %name, "a dropped step's item rows were missing or unreadable");
            }
        }
        files
    }

    /// The marks of `ids` as the app's sealed files hold them; none when one is not held.
    pub(super) fn file_refs<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a String>,
    ) -> Option<Vec<RunInputRef>> {
        let blobs = &self.state.component.blobs.records;
        ids.into_iter()
            .map(|id| {
                let record = blobs.get(&parse_hex32(id)?)?;
                let seal = record.file.as_ref().filter(|f| !f.log)?;
                Some(RunInputRef {
                    id: id.clone(),
                    size: record.size,
                    sha256: hex::encode(&seal.sha256.0),
                })
            })
            .collect()
    }

    /// Adds `delta` references to each distinct file in `ids`.
    pub(super) fn pin_files<'a>(
        &mut self,
        tx: &mut StateTx<'_>,
        ids: impl IntoIterator<Item = &'a String>,
        delta: i64,
        ts_ms: u64,
    ) {
        let mut deltas = BTreeMap::new();
        for id in ids.into_iter().filter_map(|i| parse_hex32(i)) {
            *deltas.entry(id).or_insert(0) += delta;
        }
        self.state.component.blobs.count(tx, &deltas, ts_ms);
    }

    /// `pipelineStart`: a run with every step pending, its inputs pinned. Refused when the id is
    /// known, the app has [`MAX_ACTIVE_PIPELINE_RUNS`] running, or an input is not a held file.
    pub(super) fn apply_pipeline_start(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        entry: &PipelineStartEntry,
    ) -> Applied {
        let no_op = |why| host_answer(index, false, why);
        let head = &self.state.component.head;
        let well_formed = name_fits(&entry.id)
            && !entry.steps.is_empty()
            && entry.steps.len() <= calimero_pipeline::MAX_STEPS
            && entry.steps.iter().all(|s| name_fits(s))
            && entry.retry_of.as_deref().is_none_or(name_fits)
            && entry.limits.keys().all(|s| entry.steps.contains(s));
        if !well_formed {
            return no_op(BAD_START);
        }
        if let Some(known) = self.state.component.tables.pipelines().get(&entry.id) {
            // A start the leader re-proposed after losing its answer is the same run: say so.
            return if same_start(&known, entry) {
                host_answer(index, true, "")
            } else {
                no_op(KNOWN)
            };
        }
        if head.active_pipelines.contains(&entry.id) {
            return no_op(KNOWN);
        }
        if entry
            .key
            .as_ref()
            .is_some_and(|k| self.state.component.tables.pipeline_keys().contains_key(k))
        {
            return no_op(KEY_TAKEN);
        }
        if head.active_pipelines.len() >= MAX_ACTIVE_PIPELINE_RUNS {
            return no_op(TOO_MANY_PIPELINE_RUNS);
        }
        let files: BTreeSet<&String> = entry.inputs.values().flatten().collect();
        if !(files.iter()).all(|f| self.may_name_input(f, &entry.caller, entry.own_uploads)) {
            return no_op(INPUT_NOT_HELD);
        }
        let Some(held) = self.file_refs(files.iter().copied()) else {
            return no_op(INPUT_NOT_HELD);
        };
        let mut run_scopes = BTreeSet::new();
        if let (Some(grant), Some(_), Some(_)) =
            (&entry.run_scope, &entry.retention, &entry.final_steps)
        {
            match self.grant_run_scope(tx, &entry.id, grant, &files) {
                Ok(held) => run_scopes = held,
                Err(why) => return no_op(why),
            }
        } else if self.any_scoped(files.iter().copied()) {
            return no_op(INPUT_NOT_HELD);
        }
        let record = PipelineRun {
            id: entry.id.clone(),
            pipeline: entry.pipeline.clone(),
            version: entry.version.clone(),
            hash: entry.hash.clone(),
            compute_bundle: entry.compute_bundle.clone(),
            modules: entry.modules.clone(),
            owner: entry.owner.clone(),
            inputs: entry.inputs.clone(),
            input_files: held.into_iter().map(|f| (f.id.clone(), f)).collect(),
            params: entry.params.clone(),
            caller: entry.caller.clone(),
            payer: entry.payer.clone(),
            start_ts_ms: entry.ts_ms,
            state: PipelineState::Running,
            cancel_requested: false,
            fail_fast: entry.fail_fast,
            stopping: false,
            steps: entry
                .steps
                .iter()
                .map(|s| (s.clone(), StepState::default()))
                .collect(),
            end_ts_ms: None,
            cost: entry.cost,
            cost_so_far: 0,
            usage: entry.usage,
            usage_so_far: Units::default(),
            usage_held: Units::default(),
            retry_of: entry.retry_of.clone(),
            limits: entry.limits.clone(),
            key: entry.key.clone(),
            secret_params: entry.secret_params.clone(),
            final_steps: entry.final_steps.clone(),
            final_files: BTreeMap::new(),
            retention: entry
                .retention
                .as_ref()
                .filter(|_| entry.final_steps.is_some())
                .map(|_| Retention {
                    run_scopes,
                    ..Retention::default()
                }),
        };
        if record.final_steps.is_some() {
            self.hold_files(tx, record.input_files.keys());
        }
        let _new = self
            .state
            .component
            .tables
            .pipelines()
            .insert(record.id.clone(), record.clone());
        if let Some(key) = &record.key {
            let _new = self
                .state
                .component
                .tables
                .pipeline_keys()
                .insert(key.clone(), record.id.clone());
        }
        let _new = self
            .state
            .component
            .head
            .active_pipelines
            .insert(entry.id.clone());
        let c = &mut self.state.component;
        c.head.last_ts_ms = c.head.last_ts_ms.max(entry.ts_ms);
        self.pin_files(tx, files, 1, entry.ts_ms);
        host_answer(index, true, "")
    }

    /// `pipelineStep`: the first decision for a pending step, or more runs for a running
    /// fan-out. A start that does not fit changes nothing, so it is decided again; one that can
    /// never work fails the step.
    pub(super) fn apply_pipeline_step(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        entry: &StepDecisionEntry,
    ) -> Applied {
        let no_op = |why| host_answer(index, false, why);
        let Some(mut pipeline) = self.state.component.tables.pipelines().get(&entry.run) else {
            return no_op(NOT_RUNNING);
        };
        if pipeline.state != PipelineState::Running {
            return no_op(NOT_RUNNING);
        }
        let Some(step) = pipeline.steps.get(&entry.step) else {
            return no_op(NO_SUCH_STEP);
        };
        let between_waves = step.started < step.fan.total;
        let running = step.status == StepStatus::Running;
        match (&entry.decision, step.status) {
            (StepVerdict::More { .. }, StepStatus::Running) => {}
            (StepVerdict::More { .. }, _) => return no_op(NOT_FAN_OUT),
            (_, StepStatus::Pending) => {}
            (StepVerdict::Failed { .. }, StepStatus::Running) if between_waves => {}
            _ => return no_op(DECIDED),
        }
        let ts_ms = entry.ts_ms;
        let c = &mut self.state.component;
        c.head.last_ts_ms = c.head.last_ts_ms.max(ts_ms);
        let mut hit_any = false;
        let mut capped = false;
        let (status, reason) = match &entry.decision {
            StepVerdict::Start { runs, fan, cached } => {
                if pipeline.cancel_requested || pipeline.stopping {
                    return no_op(CANCELLING);
                }
                if pipeline.over_cap(runs) {
                    return no_op(COST_CAP);
                }
                if pipeline.over_usage(runs) {
                    return no_op(BUDGET_EXHAUSTED);
                }
                let started =
                    if fan.well_formed() && runs.len() + cached.len() <= fan.total as usize {
                        self.start_wave(
                            tx,
                            &pipeline,
                            &entry.step,
                            0,
                            (runs, cached),
                            "BAD_START",
                            ts_ms,
                        )
                    } else {
                        Err(Refusal::Failed("BAD_START"))
                    };
                match started {
                    Ok(wave) => {
                        if let Some(step) = pipeline.steps.get_mut(&entry.step) {
                            step.started = wave.started;
                            step.fan = *fan;
                        }
                        hit_any = !wave.hits.is_empty();
                        pipeline.reserve(&entry.step, runs);
                        pipeline.hold(&wave.fresh);
                        self.record_hits(tx, &mut pipeline, &entry.step, wave.hits, ts_ms);
                        (StepStatus::Running, None)
                    }
                    Err(Refusal::NoRoom) => return no_op(NO_ROOM),
                    Err(Refusal::CacheGone) => return no_op(CACHE_GONE),
                    Err(Refusal::Failed(code)) => (StepStatus::Failed, Some(code.to_owned())),
                }
            }
            StepVerdict::More { runs, cached } => {
                if pipeline.cancel_requested || pipeline.stopping {
                    return no_op(STEP_STOPPING);
                }
                if pipeline.over_cap(runs) {
                    return no_op(COST_CAP);
                }
                if pipeline.over_usage(runs) {
                    return no_op(BUDGET_EXHAUSTED);
                }
                match self.start_more_runs(tx, &pipeline, &entry.step, (runs, cached), ts_ms) {
                    Ok(wave) => {
                        if let Some(step) = pipeline.steps.get_mut(&entry.step) {
                            step.started += wave.started;
                        }
                        hit_any = !wave.hits.is_empty();
                        pipeline.reserve(&entry.step, runs);
                        pipeline.hold(&wave.fresh);
                        self.record_hits(tx, &mut pipeline, &entry.step, wave.hits, ts_ms);
                        (StepStatus::Running, None)
                    }
                    Err(Refusal::NoRoom) => return no_op(NO_ROOM),
                    Err(Refusal::CacheGone) => return no_op(CACHE_GONE),
                    Err(Refusal::Failed(code)) if code == NOT_NEXT => return no_op(NOT_NEXT),
                    Err(Refusal::Failed(code)) if code == STEP_STOPPING => {
                        return no_op(STEP_STOPPING)
                    }
                    Err(Refusal::Failed(code)) => {
                        self.stop_step_runs(&pipeline, &entry.step);
                        (StepStatus::Failed, Some(code.to_owned()))
                    }
                }
            }
            StepVerdict::Skipped => (StepStatus::Skipped, None),
            StepVerdict::UpstreamFailed => (StepStatus::UpstreamFailed, None),
            StepVerdict::Cancelled => (StepStatus::Cancelled, None),
            StepVerdict::Failed { reason }
                if running && (reason == COST_CAP || reason == BUDGET_EXHAUSTED) =>
            {
                // The runs already going finish and are paid for; only new ones are refused.
                capped = true;
                (StepStatus::Running, Some(reason.clone()))
            }
            StepVerdict::Failed { reason } => {
                self.stop_step_runs(&pipeline, &entry.step);
                (
                    StepStatus::Failed,
                    Some(reason.chars().take(MAX_NAME_BYTES).collect()),
                )
            }
        };
        if let Some(step) = pipeline.steps.get_mut(&entry.step) {
            step.status = status;
            if reason.is_some() {
                step.reason = reason;
            }
        }
        if capped {
            if let Some(step) = pipeline.steps.get_mut(&entry.step) {
                step.capped = true;
            }
        }
        if hit_any || capped {
            self.settle_step(&mut pipeline, &entry.step);
        }
        self.settle_after_change(tx, &mut pipeline, ts_ms);
        let _new = self
            .state
            .component
            .tables
            .pipelines()
            .insert(pipeline.id.clone(), pipeline.clone());
        host_answer(index, true, "")
    }

    /// The next wave of a running fan-out: it continues where the step's runs end, never past
    /// the step's total and never once its failures have passed what it tolerates.
    fn start_more_runs(
        &mut self,
        tx: &mut StateTx<'_>,
        pipeline: &PipelineRun,
        step: &str,
        wave: (&[StepRun], &[CachedRun]),
        ts_ms: u64,
    ) -> Result<Wave, Refusal> {
        let Some(state) = pipeline.steps.get(step) else {
            return Err(Refusal::Failed(NOT_NEXT));
        };
        if state.failed_items > state.fan.allowed || state.capped {
            return Err(Refusal::Failed(STEP_STOPPING));
        }
        let first = state.started as usize;
        let n = wave.0.len() + wave.1.len();
        if n == 0 || first + n > state.fan.total as usize {
            return Err(Refusal::Failed(NOT_NEXT));
        }
        self.start_wave(tx, pipeline, step, first, wave, NOT_NEXT, ts_ms)
    }

    /// Starts the runs of a wave and finds its cache hits: the wave covers the indices from
    /// `first`, a hit whose entry or outputs are gone ends it there, and nothing before that is lost.
    #[allow(clippy::too_many_arguments)]
    fn start_wave(
        &mut self,
        tx: &mut StateTx<'_>,
        pipeline: &PipelineRun,
        step: &str,
        first: usize,
        (runs, cached): (&[StepRun], &[CachedRun]),
        bad: &'static str,
        ts_ms: u64,
    ) -> Result<Wave, Refusal> {
        let slots = wave_slots(&pipeline.id, step, first, runs, cached)
            .filter(|s| !s.is_empty() && cached.len() <= MAX_CACHED_PER_DECISION)
            .ok_or(Refusal::Failed(bad))?;
        let mut hits = Vec::new();
        let mut kept = slots.len();
        for (n, slot) in slots.iter().enumerate() {
            let Slot::Hit(index, c) = slot else { continue };
            let held = self
                .state
                .component
                .tables
                .step_cache()
                .get(&c.key)
                .filter(|e| self.file_refs(e.outputs.iter().map(|o| &o.id)).is_some());
            let Some(entry) = held else {
                kept = n;
                break;
            };
            hits.push((
                u32::try_from(*index).unwrap_or(u32::MAX),
                c.key.clone(),
                entry,
            ));
        }
        if kept == 0 {
            return Err(Refusal::CacheGone);
        }
        let fresh: Vec<(usize, &StepRun)> = slots[..kept]
            .iter()
            .filter_map(|s| match s {
                Slot::Run(i, r) => Some((*i, *r)),
                Slot::Hit(..) => None,
            })
            .collect();
        self.start_runs_from(tx, pipeline, step, &fresh, ts_ms)?;
        let started = u32::try_from(kept).unwrap_or(u32::MAX);
        let fresh = fresh.iter().map(|(_, r)| (*r).clone()).collect();
        Ok(Wave {
            started,
            hits,
            fresh,
        })
    }

    /// Takes the cache hits of a wave into the step as finished runs.
    fn record_hits(
        &mut self,
        tx: &mut StateTx<'_>,
        pipeline: &mut PipelineRun,
        step: &str,
        hits: Vec<(u32, String, CacheEntry)>,
        ts_ms: u64,
    ) {
        for (index, key, entry) in hits {
            self.pin_files(tx, entry.outputs.iter().map(|o| &o.id), 1, ts_ms);
            self.place_outputs(tx, pipeline, step, entry.outputs.iter().map(|o| &o.id));
            if let Some(state) = pipeline.steps.get_mut(step) {
                state.finished += 1;
                state.cached_count += 1;
                state.cached_items += state.items_of(index);
                let item = ItemRow {
                    cached_key: Some(key.clone()),
                    outputs: entry.outputs.clone(),
                    result: entry.result.as_ref().and_then(|r| keep_result(state, &r.0)),
                };
                Self::write_item(
                    &self.state.component.tables,
                    &pipeline.id,
                    step,
                    index,
                    item,
                );
            }
            self.touch_cache(&key, entry, ts_ms);
        }
    }

    /// Records the runs as queued compute runs, linked to their step by index, and pins their
    /// inputs.
    fn start_runs_from(
        &mut self,
        tx: &mut StateTx<'_>,
        pipeline: &PipelineRun,
        step: &str,
        runs: &[(usize, &StepRun)],
        ts_ms: u64,
    ) -> Result<(), Refusal> {
        if runs.is_empty() {
            return Ok(());
        }
        let ids_ok = runs.iter().all(|(_, r)| {
            !r.method.is_empty()
                && r.args.0.len() <= host::MAX_COMPUTE_ARGS_BYTES
                && r.inputs.len() <= host::MAX_PIPELINE_RUN_INPUTS
        });
        if runs.len() > MAX_STEP_RUNS || !ids_ok {
            return Err(Refusal::Failed("BAD_START"));
        }
        let pinned = |b: &String| pipeline.modules.values().any(|m| m == b);
        if !runs
            .iter()
            .all(|(_, r)| r.compute_bundle.as_ref().is_none_or(pinned))
        {
            return Err(Refusal::Failed("UNKNOWN_MODULE"));
        }
        let head = &self.state.component.head;
        if head.active_runs.len() + runs.len() > host::MAX_ACTIVE_RUNS {
            return Err(Refusal::NoRoom);
        }
        if runs.iter().any(|(_, r)| {
            head.active_runs.contains(&r.run)
                || self.state.component.tables.runs().contains_key(&r.run)
        }) {
            return Err(Refusal::Failed("RUN_EXISTS"));
        }
        let mut records = Vec::new();
        for (index, r) in runs {
            let Some(inputs) = self.file_refs(&r.inputs) else {
                return Err(Refusal::Failed("INPUT_NOT_HELD"));
            };
            records.push((*index, *r, inputs));
        }
        let bundle = self
            .state
            .bundle
            .clone()
            .unwrap_or_else(|| pipeline.compute_bundle.clone());
        for (index, r, inputs) in records {
            let record = RunRecord {
                run: r.run.clone(),
                method: r.method.clone(),
                args: r.args.clone(),
                args_hash: hex::encode(calimero_identity::sha256(&r.args.0)),
                inputs: inputs.clone(),
                caps: r.caps,
                result_method: String::new(),
                bundle: bundle.clone(),
                compute_bundle: Some(
                    r.compute_bundle
                        .clone()
                        .unwrap_or_else(|| pipeline.compute_bundle.clone()),
                ),
                caller: pipeline.caller.clone(),
                owner: pipeline.owner.clone(),
                start_ts_ms: ts_ms,
                state: RunState::Queued,
                cancel_requested: false,
                attempts: Vec::new(),
                final_: None,
                pipeline: Some(PipelineLink {
                    run: pipeline.id.clone(),
                    step: step.to_owned(),
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                }),
                cache_key: r.cache_key.clone(),
                pool: r.pool.clone(),
                log: None,
            };
            let _new = self
                .state
                .component
                .tables
                .runs()
                .insert(record.run.clone(), record);
            let _new = self.state.component.head.active_runs.insert(r.run.clone());
            self.pin_inputs(tx, &inputs, 1, ts_ms);
        }
        Ok(())
    }

    /// Tells the active runs of pipeline run `pipeline` (of its `step`, or of every step) to stop.
    ///
    /// Reads the run records of that pipeline run (or step) alone: a range of the runs table's
    /// `pipeline` index.
    fn flag_cancel(&self, pipeline: &str, step: Option<&str>) {
        let prefix = format!("{pipeline}.");
        let mut linked = vec![KeyPart::Str(pipeline.to_owned())];
        linked.extend(step.map(|s| KeyPart::Str(s.to_owned())));
        let mut runs = self.state.component.tables.runs();
        let active = &self.state.component.head.active_runs;
        for (run, mut record) in runs.find("pipeline", &linked, None, None) {
            if !run.starts_with(&prefix) || !active.contains(&run) || record.cancel_requested {
                continue;
            }
            record.cancel_requested = true;
            let _new = runs.insert(run, record);
        }
    }

    fn stop_step_runs(&self, pipeline: &PipelineRun, step: &str) {
        self.flag_cancel(&pipeline.id, Some(step));
    }

    /// `pipelineCancel`: the run stops starting steps, and its running steps' runs are told to
    /// stop. Pending steps are ended by the leader's `Cancelled` decisions.
    pub(super) fn apply_pipeline_cancel(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        entry: &PipelineCancelEntry,
    ) -> Applied {
        let Some(mut pipeline) = self.state.component.tables.pipelines().get(&entry.run) else {
            return host_answer(index, false, NOT_RUNNING);
        };
        if pipeline.cancel_requested {
            return host_answer(index, true, "");
        }
        if pipeline.state != PipelineState::Running {
            return host_answer(index, false, NOT_RUNNING);
        }
        let c = &mut self.state.component;
        c.head.last_ts_ms = c.head.last_ts_ms.max(entry.ts_ms);
        pipeline.cancel_requested = true;
        self.flag_cancel(&pipeline.id, None);
        self.settle_running_steps(&mut pipeline);
        self.settle_pipeline(tx, &mut pipeline, entry.ts_ms);
        let _new = self
            .state
            .component
            .tables
            .pipelines()
            .insert(pipeline.id.clone(), pipeline.clone());
        host_answer(index, true, "")
    }

    /// Whether `step`'s outputs stay in the run: it started under `Feature::FinalOutputsOnly` and
    /// its `outputs` do not name the step.
    fn hides_outputs(pipeline: &PipelineRun, step: &str) -> bool {
        pipeline
            .final_steps
            .as_ref()
            .is_some_and(|f| !f.contains(step))
    }

    /// Holds each of the app's sealed files `ids` names ([`crate::component::blobs::FileSeal::held`]).
    fn hold_files<'a>(&mut self, tx: &mut StateTx<'_>, ids: impl Iterator<Item = &'a String>) {
        for id in ids.filter_map(|id| parse_hex32(id)) {
            self.state.component.blobs.hold(tx, &id);
        }
    }

    /// Whether `caller` may name the sealed file `id` as an input of a new run
    /// ([`crate::component::blobs::FileSeal::named_by`]). A key's uploads carry its name and,
    /// for a key that acts as the person, the account's; apply cannot tell the two apart, so the
    /// API (which can) holds a pipeline key to its own.
    fn may_name_input(&self, id: &str, caller: &Caller, own_outputs: bool) -> bool {
        let keyed = match caller {
            Caller::ApiKey { key, account } => Some(crate::node::key_uploader(account, key)),
            _ => None,
        };
        let names: Vec<&str> = keyed
            .as_deref()
            .into_iter()
            .chain(caller.account())
            .collect();
        let blobs = &self.state.component.blobs.records;
        parse_hex32(id)
            .and_then(|id| blobs.get(&id))
            .and_then(|r| r.file.as_ref())
            .is_some_and(|f| f.named_by(&names, own_outputs))
    }

    /// Settles the visibility of the files `step` of `pipeline` made: a final step's are counted
    /// as the run's final outputs, every other step's held.
    fn place_outputs<'a>(
        &mut self,
        tx: &mut StateTx<'_>,
        pipeline: &mut PipelineRun,
        step: &str,
        ids: impl Iterator<Item = &'a String>,
    ) {
        if pipeline.final_steps.is_none() {
            return;
        }
        if Self::hides_outputs(pipeline, step) {
            self.hold_files(tx, ids);
            return;
        }
        for id in ids {
            if self.count_final(tx, id, 1) {
                *pipeline.final_files.entry(id.clone()).or_default() += 1;
            }
        }
    }

    /// Adds `delta` to the final-output count of the file `id`; whether the app holds it.
    fn count_final(&mut self, tx: &mut StateTx<'_>, id: &str, delta: i64) -> bool {
        let Some(id) = parse_hex32(id) else {
            return false;
        };
        self.state.component.blobs.count_final(tx, &id, delta)
    }

    /// A job of a budgeted pipeline run starts another attempt: it holds one more grant, or the
    /// attempt is refused when the budget has no more to hold. Any other run holds nothing.
    pub(super) fn hold_retry(&mut self, record: &RunRecord) -> Result<(), &'static str> {
        let Some(link) = &record.pipeline else {
            return Ok(());
        };
        let Some(mut pipeline) = self.state.component.tables.pipelines().get(&link.run) else {
            return Ok(());
        };
        let Some(left) = pipeline.usage_left() else {
            return Ok(());
        };
        let grant = Units::of(record.caps);
        if !left.covers(grant) {
            return Err(BUDGET_EXHAUSTED);
        }
        pipeline.usage_held = pipeline.usage_held.plus(grant);
        let _new = self
            .state
            .component
            .tables
            .pipelines()
            .insert(pipeline.id.clone(), pipeline);
        Ok(())
    }

    /// A compute run that belongs to a step has ended: keep its outputs and result by its index,
    /// count its items as failed if it did not finish done, and settle the step once every run it
    /// will have is final. `record` is the run as it now stands.
    pub(super) fn settle_step_run(
        &mut self,
        tx: &mut StateTx<'_>,
        record: &RunRecord,
        outputs: &[FileMark],
        (result, tainted): (&[u8], bool),
        ts_ms: u64,
    ) {
        let Some(link) = &record.pipeline else {
            return;
        };
        let made: Vec<RunInputRef> = outputs
            .iter()
            .map(|o| RunInputRef {
                id: o.id.clone(),
                size: o.size,
                sha256: hex::encode(&o.sha256.0),
            })
            .collect();
        if let (Some(key), None, false) = (&record.cache_key, failure_of(record), tainted) {
            if result.len() <= MAX_STEP_RESULT_BYTES && outputs.iter().all(|o| o.scope.is_none()) {
                let entry = CacheEntry {
                    outputs: made.clone(),
                    result: (!result.is_empty()).then(|| Bytes(result.to_vec())),
                    ts_ms,
                    source_run: record.run.clone(),
                    seq: 0,
                };
                self.cache_put(tx, key, entry, ts_ms);
            }
        }
        let Some(mut pipeline) = self.state.component.tables.pipelines().get(&link.run) else {
            // A run whose record is gone cannot say which files it hands out: none leave.
            self.hold_files(tx, made.iter().map(|o| &o.id));
            return;
        };
        let spent = pipeline.cost.map_or(0, |cap| {
            let usage = record.final_.as_ref().map(|f| f.usage).unwrap_or_default();
            let caps = Caps {
                fuel: record.caps.fuel,
                memory_mib: record.caps.memory_mib,
                wall_secs: record.caps.wall_secs,
            };
            let cost = priced_cost(
                usage.fuel,
                usage.gib_micros,
                usage.cpu_micros,
                caps,
                &cap.table,
            );
            u64::try_from(cost).unwrap_or(u64::MAX)
        });
        pipeline.cost_so_far = pipeline.cost_so_far.saturating_add(spent);
        if pipeline.usage.is_some() {
            let held = Units::of(record.caps).times(grants_held(record));
            pipeline.release(held, charged_usage(record));
        }
        let Some(step) = pipeline.steps.get_mut(&link.step) else {
            self.hold_files(tx, made.iter().map(|o| &o.id));
            return;
        };
        step.cost = step.cost.saturating_add(spent);
        if step.status != StepStatus::Running {
            // A late final delivers nothing to the step: its files stay in the run.
            if pipeline.final_steps.is_some() {
                self.hold_files(tx, made.iter().map(|o| &o.id));
            }
            if pipeline.cost.is_some() || pipeline.usage.is_some() {
                let _new = self
                    .state
                    .component
                    .tables
                    .pipelines()
                    .insert(pipeline.id.clone(), pipeline.clone());
            }
            return;
        }
        step.finished += 1;
        match failure_of(record) {
            Some(code) => {
                step.failed_items += step.items_of(link.index);
                step.reason.get_or_insert(code);
                let none = ItemRow::default();
                Self::write_item(
                    &self.state.component.tables,
                    &pipeline.id,
                    &link.step,
                    link.index,
                    none,
                );
            }
            None => {
                self.pin_files(tx, made.iter().map(|o| &o.id), 1, ts_ms);
                self.place_outputs(tx, &mut pipeline, &link.step, made.iter().map(|o| &o.id));
                if let Some(step) = pipeline.steps.get_mut(&link.step) {
                    let result = keep_result(step, result);
                    let item = ItemRow {
                        cached_key: None,
                        outputs: made,
                        result,
                    };
                    Self::write_item(
                        &self.state.component.tables,
                        &pipeline.id,
                        &link.step,
                        link.index,
                        item,
                    );
                }
            }
        }
        self.settle_step(&mut pipeline, &link.step);
        self.settle_after_change(tx, &mut pipeline, ts_ms);
        let _new = self
            .state
            .component
            .tables
            .pipelines()
            .insert(pipeline.id.clone(), pipeline.clone());
    }

    /// How many items of `step` may fail: none once the run is being stopped.
    fn allowance(pipeline: &PipelineRun, step: &StepState) -> u32 {
        if pipeline.cancel_requested || pipeline.stopping {
            0
        } else {
            step.fan.allowed
        }
    }

    /// Ends a running step whose runs are all final and either all started or no longer going to
    /// be: it succeeds only if every run was started and the failures stay within its allowance.
    /// Past the allowance it cancels the runs still going.
    fn settle_step(&mut self, pipeline: &mut PipelineRun, name: &str) {
        let Some(step) = pipeline.steps.get(name) else {
            return;
        };
        if step.status != StepStatus::Running {
            return;
        }
        let allowed = Self::allowance(pipeline, step);
        let over = step.failed_items > allowed;
        let stopped = over || step.capped || pipeline.cancel_requested || pipeline.stopping;
        if over {
            self.flag_cancel(&pipeline.id, Some(name));
        }
        let started = step.started;
        let all_final = step.finished == started;
        if !all_final || !(started == step.fan.total || stopped) {
            return;
        }
        let complete = started == step.fan.total;
        let ok = complete && !over;
        let own_reason = if over && step.fan.allowed > 0 && allowed > 0 {
            Some(TOO_MANY_FAILURES.to_owned())
        } else {
            step.reason
                .clone()
                .or_else(|| (!complete).then(|| "cancelled".to_owned()))
        };
        if let Some(step) = pipeline.steps.get_mut(name) {
            step.status = if ok {
                StepStatus::Succeeded
            } else {
                StepStatus::Failed
            };
            step.reason = if ok { None } else { own_reason };
        }
    }

    /// [`Self::settle_step`] for every running step: a step between waves has no run left to
    /// settle it when the run is cancelled.
    fn settle_running_steps(&mut self, pipeline: &mut PipelineRun) {
        let running: Vec<String> = pipeline
            .steps
            .iter()
            .filter(|(_, s)| s.status == StepStatus::Running)
            .map(|(n, _)| n.clone())
            .collect();
        for name in running {
            self.settle_step(pipeline, &name);
        }
    }

    /// After a step changed: a failed step stops a fail-fast run (pending steps end cancelled,
    /// running ones are told to stop), then the run ends if every step is settled.
    fn settle_after_change(
        &mut self,
        tx: &mut StateTx<'_>,
        pipeline: &mut PipelineRun,
        ts_ms: u64,
    ) {
        let failed = pipeline
            .steps
            .values()
            .any(|s| s.status == StepStatus::Failed);
        if pipeline.fail_fast && failed && !pipeline.stopping && !pipeline.cancel_requested {
            pipeline.stopping = true;
            for step in pipeline.steps.values_mut() {
                if step.status == StepStatus::Pending {
                    step.status = StepStatus::Cancelled;
                }
            }
            self.flag_cancel(&pipeline.id, None);
            self.settle_running_steps(pipeline);
        }
        self.settle_pipeline(tx, pipeline, ts_ms);
    }

    /// Ends the run once every step is settled and keeps its id among the finished ones, dropping
    /// the oldest records and their input and output holds. The caller writes the record.
    fn settle_pipeline(&mut self, tx: &mut StateTx<'_>, pipeline: &mut PipelineRun, ts_ms: u64) {
        let settled = pipeline.steps.values().all(|s| s.status.is_settled());
        if pipeline.state != PipelineState::Running || !settled {
            return;
        }
        pipeline.state = if pipeline.steps.values().all(|s| s.status.is_ok()) {
            if pipeline.steps.values().any(|s| s.failed_items > 0) {
                PipelineState::SucceededWithFailures
            } else {
                PipelineState::Succeeded
            }
        } else if pipeline.cancel_requested {
            PipelineState::Cancelled
        } else {
            PipelineState::Failed
        };
        pipeline.end_ts_ms = Some(ts_ms);
        pipeline.usage_held = Units::default();
        if pipeline
            .retention
            .as_ref()
            .is_some_and(|r| !r.intermediates_released)
        {
            let files = Self::step_files(&self.state.component.tables, pipeline, |s| {
                !pipeline.is_final(s)
            });
            self.pin_files(tx, &files, -1, ts_ms);
            pipeline
                .retention
                .iter_mut()
                .for_each(|r| r.intermediates_released = true);
        }
        let head = &mut self.state.component.head;
        let _was = head.active_pipelines.remove(&pipeline.id);
        head.finished_pipelines.push_back(pipeline.id.clone());
        while self.state.component.head.finished_pipelines.len() > FINISHED_PIPELINE_RUNS_KEPT {
            let Some(old) = self.state.component.head.finished_pipelines.pop_front() else {
                break;
            };
            if let Some(dropped) = self.state.component.tables.pipelines().get(&old) {
                let tables = &self.state.component.tables;
                Self::drop_step_proofs(tables, &dropped);
                let held = Self::unreleased_outputs(tables, &dropped);
                let outputs = Self::drop_step_items(tables, &dropped);
                self.pin_files(tx, held.as_ref().unwrap_or(&outputs), -1, ts_ms);
                for (id, n) in &dropped.final_files {
                    let _held = self.count_final(tx, id, -i64::from(*n));
                }
                if !dropped
                    .retention
                    .as_ref()
                    .is_some_and(|r| r.inputs_released)
                {
                    let inputs: BTreeSet<&String> = dropped.inputs.values().flatten().collect();
                    self.pin_files(tx, inputs, -1, ts_ms);
                }
                Self::release_run_scopes(tx, &dropped);
                if let Some(key) = &dropped.key {
                    let _gone = self.state.component.tables.pipeline_keys().remove(key);
                }
            }
            let _gone = self.state.component.tables.pipelines().remove(&old);
        }
    }
}

impl AppMachine {
    /// The files the item rows of the steps `keep` names pin, one per pin.
    fn step_files(
        tables: &AppTables,
        pipeline: &PipelineRun,
        keep: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut files = Vec::new();
        for (name, step) in pipeline.steps.iter().filter(|(n, _)| keep(n)) {
            files.extend(step.outputs().map(|o| o.id.clone()));
            for (_, item) in step_items(tables, &pipeline.id, name) {
                files.extend(item.outputs.into_iter().map(|o| o.id));
            }
        }
        files
    }

    /// The output holds a run under the retention rules still has; none for a run without them.
    fn unreleased_outputs(tables: &AppTables, run: &PipelineRun) -> Option<Vec<String>> {
        let r = run.retention.as_ref()?;
        let is_final = |s: &str| run.is_final(s);
        let mut files = Vec::new();
        if !r.intermediates_released {
            files.extend(Self::step_files(tables, run, |s| !is_final(s)));
        }
        if !r.finals_released {
            files.extend(Self::step_files(tables, run, is_final));
        }
        Some(files)
    }

    /// Whether a sweep at `now_ms` would release something: an idle blob, a cache entry or a
    /// finished run's hold whose time came, and the last sweep was [`SWEEP_EVERY_MS`] ago.
    #[must_use]
    pub fn sweep_due(&self, now_ms: u64) -> bool {
        let c = &self.state.component;
        if c.head.last_sweep_ms.saturating_add(SWEEP_EVERY_MS) > now_ms {
            return false;
        }
        let final_ms = u64::from(self.result_days()) * DAY_MS;
        let cache_due = self.oldest_cache_entry().is_some_and(|(_, e)| {
            e.ts_ms.saturating_add(super::step_cache::CACHE_TTL_MS) <= now_ms
        });
        cache_due
            || c.blobs.idle_due(now_ms)
            || c.head.finished_pipelines.iter().any(|id| {
                let Some(run) = self.pipeline_head(id) else {
                    return false;
                };
                let (Some(end), Some(r)) = (run.end_ts_ms, run.retention) else {
                    return false;
                };
                (!r.inputs_released && end.saturating_add(INPUT_RETRY_WINDOW_MS) <= now_ms)
                    || (!r.finals_released && end.saturating_add(final_ms) <= now_ms)
            })
    }

    /// Releases the holds of the finished runs whose time came at `now_ms`: the inputs
    /// [`INPUT_RETRY_WINDOW_MS`] after the run ended, the final outputs
    /// the app's `result_days` after.
    pub(super) fn sweep_pipelines(&mut self, tx: &mut StateTx<'_>, now_ms: u64) {
        let final_ms = u64::from(self.result_days()) * DAY_MS;
        let finished: Vec<String> = self
            .state
            .component
            .head
            .finished_pipelines
            .iter()
            .cloned()
            .collect();
        for id in finished {
            let Some(mut run) = self.state.component.tables.pipelines().get(&id) else {
                continue;
            };
            let (Some(end), Some(r)) = (run.end_ts_ms, run.retention.clone()) else {
                continue;
            };
            let due = |window: u64| end.saturating_add(window) <= now_ms;
            if !r.inputs_released && due(INPUT_RETRY_WINDOW_MS) {
                let inputs: BTreeSet<&String> = run.inputs.values().flatten().collect();
                self.pin_files(tx, inputs, -1, now_ms);
                Self::release_run_scopes(tx, &run);
                run.retention.iter_mut().for_each(|r| {
                    r.inputs_released = true;
                    r.run_scopes.clear();
                });
            }
            if !r.finals_released && due(final_ms) {
                let files =
                    Self::step_files(&self.state.component.tables, &run, |s| run.is_final(s));
                self.pin_files(tx, &files, -1, now_ms);
                for (id, n) in std::mem::take(&mut run.final_files) {
                    let _held = self.count_final(tx, &id, -i64::from(n));
                }
                run.retention
                    .iter_mut()
                    .for_each(|r| r.finals_released = true);
            }
            if run.retention != Some(r) {
                let _new = self
                    .state
                    .component
                    .tables
                    .pipelines()
                    .insert(id.clone(), run.clone());
            }
        }
    }
}

/// Whether two start records agree on `finalSteps`: a retry across the cluster version that
/// brings the feature carries one where the logged start had none, and is still the same start.
fn both_or_either(known: &Option<BTreeSet<String>>, entry: &Option<BTreeSet<String>>) -> bool {
    match (known, entry) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The result to keep for a run while the step's results stay within [`MAX_STEP_RESULTS_BYTES`];
/// past it none are kept (those already stored are hidden when read), so a reference to them
/// fails whatever the order the runs ended in.
fn keep_result(step: &mut StepState, result: &[u8]) -> Option<Bytes> {
    if result.is_empty() || result.len() > MAX_STEP_RESULT_BYTES || step.results_too_large {
        return None;
    }
    let held = step.results_bytes as usize + result.len();
    if held > MAX_STEP_RESULTS_BYTES {
        step.results_too_large = true;
        return None;
    }
    step.results_bytes = u32::try_from(held).unwrap_or(u32::MAX);
    Some(Bytes(result.to_vec()))
}

/// The item rows of `step` of pipeline run `pipeline`, by index: one key range of the
/// `stepItems` table, nothing read for a run that has no row.
pub(super) fn step_items(tables: &AppTables, pipeline: &str, step: &str) -> Vec<(u32, ItemRow)> {
    let prefix = [
        KeyPart::Str(pipeline.to_owned()),
        KeyPart::Str(step.to_owned()),
    ];
    tables
        .step_items()
        .under(&prefix)
        .into_iter()
        .map(|((_, _, index), item)| (index, item))
        .collect()
}

/// The id of run `index` of `step`, fixed by the pipeline run so a repeated start is no new run.
#[must_use]
pub fn run_id(pipeline: &str, step: &str, index: usize) -> String {
    format!("{pipeline}.{step}.{index}")
}

/// Why a start was not recorded.
enum Refusal {
    /// The app's active runs are full: try again later.
    NoRoom,
    /// The wave's first cache hit is gone: decide again.
    CacheGone,
    /// The step can never start; the code says why.
    Failed(&'static str),
}

/// A wave as apply took it: how many indices it covers, and the cache hits among them.
struct Wave {
    started: u32,
    hits: Vec<(u32, String, CacheEntry)>,
    /// The runs the wave made records of: fewer than the decision's when a hit was gone.
    fresh: Vec<StepRun>,
}

/// One index of a wave: a run to start or a cache hit.
enum Slot<'a> {
    Run(usize, &'a StepRun),
    Hit(usize, &'a CachedRun),
}

/// The wave's indices from `first` in order, each a hit or the next run; none if the hits and
/// runs do not tile the indices or a run's id is not its index's.
fn wave_slots<'a>(
    pipeline: &str,
    step: &str,
    first: usize,
    runs: &'a [StepRun],
    cached: &'a [CachedRun],
) -> Option<Vec<Slot<'a>>> {
    let n = runs.len() + cached.len();
    let mut hits: BTreeMap<usize, &CachedRun> = BTreeMap::new();
    for c in cached {
        let i = c.index as usize;
        if i < first || i >= first + n || hits.insert(i, c).is_some() {
            return None;
        }
    }
    let mut next = runs.iter();
    (first..first + n)
        .map(|i| match hits.get(&i) {
            Some(c) => Some(Slot::Hit(i, c)),
            None => next
                .next()
                .filter(|r| r.run == run_id(pipeline, step, i))
                .map(|r| Slot::Run(i, r)),
        })
        .collect()
}

/// Whether `known` is the run `entry` starts: everything the caller chose and the leader pinned.
fn same_start(known: &PipelineRun, entry: &PipelineStartEntry) -> bool {
    known.pipeline == entry.pipeline
        && known.version == entry.version
        && known.hash == entry.hash
        && known.compute_bundle == entry.compute_bundle
        && known.modules == entry.modules
        && known.inputs == entry.inputs
        && known.params == entry.params
        && known.caller == entry.caller
        && known.fail_fast == entry.fail_fast
        && known.cost == entry.cost
        && known.usage == entry.usage
        && known.retry_of == entry.retry_of
        && known.limits == entry.limits
        && known.key == entry.key
        && known.secret_params == entry.secret_params
        && both_or_either(&known.final_steps, &entry.final_steps)
        && known
            .steps
            .keys()
            .eq(entry.steps.iter().collect::<BTreeSet<_>>())
}

#[cfg(test)]
mod reason_code_tests {
    use super::*;

    /// The stored code is what serde writes for every reason, never empty.
    #[test]
    fn every_reason_code_is_its_wire_name() {
        for reason in [
            FailedReason::Fuel,
            FailedReason::Memory,
            FailedReason::Trap,
            FailedReason::AppError,
            FailedReason::Integrity,
            FailedReason::Cancelled,
            FailedReason::Lost,
            FailedReason::Refused,
            FailedReason::Timeout,
            FailedReason::Quota,
            FailedReason::NotGranted,
            FailedReason::TooLarge,
        ] {
            let wire = serde_json::to_value(reason).unwrap();
            assert_eq!(serde_json::Value::String(reason_code(reason)), wire);
        }
    }
}

#[cfg(test)]
mod earlier_shape_tests {
    use super::*;

    fn output(id: &str) -> serde_json::Value {
        serde_json::json!([{ "id": id, "size": 1, "sha256": "00".repeat(32) }])
    }

    /// A step as 1.0.0-rc.19 stored and answered it: a fan-out of five items two at a time, run 0
    /// answered from the cache, run 1 done with a result, run 2 failed.
    fn rc19_step() -> serde_json::Value {
        serde_json::json!({
            "status": "succeeded",
            "runs": ["p.a.0", "p.a.1", "p.a.2"],
            "runOutputs": { "0": output("f0"), "1": output("f1") },
            "runResults": { "1": "aGk=" },
            "resultsTooLarge": false,
            "reason": null,
            "fan": { "total": 3, "items": 5, "batch": 2, "allowed": 1 },
            "finished": 3,
            "failedItems": 1,
            "cachedRuns": [0],
            "cachedKeys": { "0": "k0" },
        })
    }

    #[test]
    fn a_step_in_the_rc19_shape_reads_with_its_counters_and_data() {
        let mut step: StepState = serde_json::from_value(rc19_step()).unwrap();
        assert_eq!(step.started, 3, "started is the runs it named");
        assert_eq!((step.cached_count, step.cached_items), (1, 2));
        assert!(!step.is_cached(), "one of three runs came from the cache");
        assert_eq!(step.results_bytes, 2);
        assert_eq!(step.legacy_items, 3);
        // No item rows exist for it; its finished runs' data is the record's own.
        step.fill("p", "a", []);
        assert!(!step.items_unreadable, "{step:?}");
        assert_eq!(step.runs, ["p.a.0", "p.a.1", "p.a.2"]);
        assert_eq!(
            step.outputs().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            ["f0", "f1"]
        );
        assert_eq!(step.run_results[&1].0, b"hi");
        assert_eq!(step.cached_keys[&0], "k0");
    }

    #[test]
    fn a_step_in_the_rc19_shape_finishing_on_this_release_counts_both() {
        let mut old = rc19_step();
        old["status"] = "running".into();
        old["fan"]["total"] = 4.into();
        old["runs"] = serde_json::json!(["p.a.0", "p.a.1", "p.a.2", "p.a.3"]);
        let mut step: StepState = serde_json::from_value(old).unwrap();
        // Run 3 ends here and writes its row; the record is stored again in this shape.
        step.finished += 1;
        let stored = serde_json::to_value(&step).unwrap();
        let mut step: StepState = serde_json::from_value(stored).unwrap();
        let row = ItemRow {
            cached_key: None,
            outputs: vec![],
            result: None,
        };
        step.fill("p", "a", [(3, row)]);
        assert!(!step.items_unreadable, "{step:?}");
        assert_eq!(step.started, 4);
        assert_eq!(step.outputs().count(), 2);
    }

    #[test]
    fn a_step_in_this_shape_reads_back_as_written() {
        let mut step: StepState = serde_json::from_value(rc19_step()).unwrap();
        step.legacy_items = 0;
        step.run_outputs.clear();
        step.run_results.clear();
        step.cached_keys.clear();
        step.runs.clear();
        let back: StepState = serde_json::from_value(serde_json::to_value(&step).unwrap()).unwrap();
        assert_eq!(back, step);
    }
}
