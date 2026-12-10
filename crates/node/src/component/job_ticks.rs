//! A job's ticks: each is a compute run of its runner, granted from the job's budget, and its
//! result is a command list the node judges at apply ([jobs](https://calimero-network.github.io/core/protocol/compute-actions/#jobs)).
//!
//! The judgment is a function of the result, the job's record and its files alone, so every
//! replica starts, delivers or ends the same; a list that breaks a rule fails the job and starts
//! nothing.

use std::collections::BTreeSet;

use calimero_app_host as host;
use calimero_collections::encoding::key::KeyPart;
use calimero_log::{Bytes, StateTx};
use serde::Deserialize;
use serde_json::{json, Value};

use super::blobs::BlobRecord;
use super::budget::Units;
use super::budget::BUDGET_EXHAUSTED;
use super::jobs::{
    job_file_id, Delivery, Job, JobPin, JobState, JobStep, StepEnd, StepRow, StepStatus,
};
use super::runs::{
    ComputeStart, FailedReason, FinalOutcome, RunCaps, RunInputRef, RunRecord, RunState,
};
use super::tables::AppTables;
use super::{parse_hex32, FileMark, FinalEntry};
use crate::app::AppMachine;

pub use calimero_app_wit::jobs::{
    MAX_DELIVER_NAME_BYTES, MAX_FAIL_REASON_BYTES, MAX_INHERITED_OUTPUTS, MAX_INHERITED_STEPS,
    MAX_JOB_DELIVERIES, MAX_JOB_KEPT_OUTPUTS, MAX_JOB_RUNS, MAX_START_INPUTS, MAX_STEP_NAME_BYTES,
    MAX_TICK_DELIVERS, MAX_TICK_LOOKUPS, MAX_TICK_STARTS, MAX_TICK_START_INPUTS,
    MAX_TICK_STEP_OUTPUTS,
};

pub const JOB_RUN_MARK: char = ':'; // only a job's run ids hold it, so no other run takes one
pub const MAX_JOB_LIFE_MS: u64 = super::DAY_MS; // a job still running past it ends EXPIRED
pub const JOB_KEEP_MS: u64 = 90 * super::DAY_MS; // how long an ended job's row and receipt rows stay unless released
pub const JOB_RELEASE_STEP: usize = 1_000; // an ended job's rows one sweep releases, all jobs told
pub const JOB_SLIM_ROWS: usize = 16; // rows one job counts as in a sweep once its rows are gone, for what slimming it reads
const _: () = assert!(JOB_RELEASE_STEP <= calimero_collections::table::MAX_LIMIT as usize); // so a short page means none left

/// Why a job failed, besides the runner's own reason.
pub const BAD_COMMANDS: &str = "BAD_COMMANDS";
pub const RUNNER_FAILED: &str = "RUNNER_FAILED";
pub const TOO_MANY_RUNS: &str = "TOO_MANY_RUNS";
pub const TOO_MANY_START_INPUTS: &str = "TOO_MANY_START_INPUTS";
pub const TICK_NOT_STARTED: &str = "TICK_NOT_STARTED";
pub const STEP_NOT_STARTED: &str = "STEP_NOT_STARTED";
pub const EXPIRED: &str = "EXPIRED";
pub const APP_TRANSFERRED: &str = "APP_TRANSFERRED";

/// Why a step ended without running, besides its run's own failure reasons.
pub const STEP_BUDGET: &str = "budget";
pub const STEP_TOO_MANY_OUTPUTS: &str = "tooManyOutputs";

/// A tick's result as the runner writes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandList {
    v: u32,
    #[serde(default)]
    state: Option<String>,
    commands: Vec<Command>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "lowercase")]
enum Command {
    Start(StartCommand),
    Deliver(DeliverCommand),
    Finish(FinishCommand),
    Fail(FailCommand),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartCommand {
    step: String,
    method: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    inputs: Vec<Input>,
    #[serde(default)]
    limits: Limits,
    #[serde(default, rename = "failFast")]
    fail_fast: Option<String>,
}

/// What a start allows its step at most, below its method's caps.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Limits {
    fuel: Option<u64>,
    wall_ms: Option<u64>,
    memory_mib: Option<u32>,
}

impl Limits {
    /// `caps` cut to these limits, the wall to whole seconds; none when one leaves nothing to run.
    fn cut(&self, caps: RunCaps) -> Option<RunCaps> {
        let secs = (self.wall_ms).map(|ms| u32::try_from(ms / 1000).unwrap_or(u32::MAX));
        let cut = RunCaps {
            fuel: self.fuel.map_or(caps.fuel, |f| f.min(caps.fuel)),
            memory_mib: (self.memory_mib).map_or(caps.memory_mib, |m| m.min(caps.memory_mib)),
            wall_secs: secs.map_or(caps.wall_secs, |s| s.min(caps.wall_secs)),
        };
        (cut.fuel > 0 && cut.memory_mib > 0 && cut.wall_secs > 0).then_some(cut)
    }
}

/// One of a start's inputs: a file by content id, or a selector the node expands.
#[derive(Deserialize)]
#[serde(untagged)]
enum Input {
    File(String),
    Select(Selector),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Selector {
    outputs_of: OutputsOf,
}

/// Whose outputs a selector names: one step of the tick the runner received, or all of its steps.
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum OutputsOf {
    Step(String),
    Tick(u32),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliverCommand {
    file: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishCommand {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailCommand {
    reason: String,
}

/// What a tick's command list asks for, every file in it one of the job's.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tick {
    pub state: Option<RunInputRef>,
    pub starts: Vec<JobStep>,
    pub delivers: Vec<Delivery>,
    /// `Ok` for `finish`, the runner's reason for `fail`.
    pub end: Option<Result<(), String>>,
    /// The packages its starts pinned, new to the job.
    pub pins: Vec<JobPin>,
}

/// The packages `result`'s starts and the job's `runner` name, as `(package, version)`, each once
/// and in order: what the leader pins for a tick before its final, read with apply's own parser.
#[must_use]
pub fn named_packages(result: &[u8], runner: &str) -> Vec<(String, String)> {
    let mut named = Vec::new();
    if let Some(host::ModuleRef::Package {
        package, version, ..
    }) = host::module_ref(runner)
    {
        named.push((package.to_owned(), version.to_owned()));
    }
    let Ok(list) = serde_json::from_slice::<CommandList>(result) else {
        return named;
    };
    for command in &list.commands {
        if let Command::Start(s) = command {
            if let Some(host::ModuleRef::Package {
                package, version, ..
            }) = host::module_ref(&s.method)
            {
                let release = (package.to_owned(), version.to_owned());
                if !named.contains(&release) {
                    named.push(release);
                }
            }
        }
    }
    named
}

/// The leader's `pins` for a tick, if apply takes them: each fits, is named by one of `named` and
/// is either new to `held` or a refusal of a held pin only an organization allowed, within
/// `MAX_JOB_MODULES` in all. Apply takes none of a list that breaks one.
fn new_pins(held: &[JobPin], pins: &[JobPin], named: &[(String, String)]) -> Vec<JobPin> {
    let mut seen: Vec<&JobPin> = held.iter().collect();
    let revokes = |pin: &JobPin| {
        pin.refused
            && held
                .iter()
                .any(|h| h.by_org && h.names(&pin.package, &pin.version))
    };
    let added = pins.iter().filter(|p| !revokes(p)).count();
    let fits = held.len() + added <= host::MAX_JOB_MODULES
        && pins.iter().all(|pin| {
            let new = revokes(pin) || !seen.iter().any(|p| p.names(&pin.package, &pin.version));
            seen.push(pin);
            new && pin.fits() && named.iter().any(|(p, v)| pin.names(p, v))
        });
    if fits {
        pins.to_vec()
    } else {
        Vec::new()
    }
}

/// A start's input ids in the order written, selectors expanded against `steps`, the rows of the
/// ticks before `tick`; each id once, and `true` for one the runner wrote itself. Each written id,
/// and each row and id a selector reads, overlaps included, is charged against `left`, the tick's bound. `Err` is the
/// code the job fails with.
fn start_inputs(
    inputs: Vec<Input>,
    steps: &dyn Steps,
    tick: u32,
    left: &mut usize,
) -> Result<Vec<(String, bool)>, &'static str> {
    let (mut seen, mut written_seen, mut expanded) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
    let mut ids = Vec::new();
    for input in inputs {
        let (cids, written) = match input {
            Input::File(cid) => {
                *left = left.checked_sub(1).ok_or(TOO_MANY_START_INPUTS)?;
                (vec![cid], true)
            }
            Input::Select(Selector { outputs_of }) if expanded.contains(&outputs_of) => continue,
            Input::Select(Selector { outputs_of }) => {
                let cids = selected(&outputs_of, steps, tick, left)?;
                expanded.push(outputs_of);
                (cids, false)
            }
        };
        for cid in cids {
            if written && !written_seen.insert(cid.clone()) {
                return Err(BAD_COMMANDS);
            }
            if seen.insert(cid.clone()) {
                ids.push((cid, written));
            }
            if ids.len() > MAX_START_INPUTS {
                return Err(TOO_MANY_START_INPUTS);
            }
        }
    }
    Ok(ids)
}

/// The content ids of the outputs `of` names among `steps`, the ticks before `tick`; a step that
/// did not end done made none. Each row read and id found is charged against `left`.
fn selected(
    of: &OutputsOf,
    steps: &dyn Steps,
    tick: u32,
    left: &mut usize,
) -> Result<Vec<String>, &'static str> {
    match of {
        OutputsOf::Step(name) => steps.of_step(name, tick, left),
        OutputsOf::Tick(n) => steps.of_tick(*n, tick, left),
    }
}

/// A job's step rows as selectors read them: the content ids of done steps, by step name or tick,
/// among the ticks before `before`, in start order. Each row read costs one unit of `left` and each
/// id another; a read that would pass it stops with `TOO_MANY_START_INPUTS`, and a name or tick
/// with no rows is `BAD_COMMANDS`.
pub trait Steps {
    fn of_step(
        &self,
        name: &str,
        before: u32,
        left: &mut usize,
    ) -> Result<Vec<String>, &'static str>;
    fn of_tick(&self, n: u32, before: u32, left: &mut usize) -> Result<Vec<String>, &'static str>;
}

/// No rows: every selector fails.
struct NoSteps;

impl Steps for NoSteps {
    fn of_step(&self, _: &str, _: u32, _: &mut usize) -> Result<Vec<String>, &'static str> {
        Err(BAD_COMMANDS)
    }
    fn of_tick(&self, _: u32, _: u32, _: &mut usize) -> Result<Vec<String>, &'static str> {
        Err(BAD_COMMANDS)
    }
}

/// What the rows of `job` among `tables` made, by step name through the table's `step` index and by
/// tick through the key's range, so a selector reads the rows it names alone.
pub(super) struct StepRows<'a> {
    pub(super) tables: &'a AppTables,
    pub(super) job: &'a str,
}

/// Charges `left` for `row` and its ids, and adds them to `out`.
fn take(row: &StepRow, left: &mut usize, out: &mut Vec<String>) -> Result<(), &'static str> {
    let ids = row.end.iter().flat_map(|e| e.outputs.iter());
    let cost = 1 + row.end.as_ref().map_or(0, |e| e.outputs.len());
    *left = left.checked_sub(cost).ok_or(TOO_MANY_START_INPUTS)?;
    out.extend(ids.cloned());
    Ok(())
}

impl Steps for StepRows<'_> {
    fn of_step(
        &self,
        name: &str,
        before: u32,
        left: &mut usize,
    ) -> Result<Vec<String>, &'static str> {
        let at = [
            KeyPart::Str(self.job.to_owned()),
            KeyPart::Str(name.to_owned()),
        ];
        let n = u32::try_from(*left).unwrap_or(u32::MAX).saturating_add(1);
        let mut rows = self.tables.job_steps().first_n("step", &at, n);
        rows.retain(|((_, tick, _), _)| *tick < before);
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = Vec::new();
        for (_, row) in &rows {
            take(row, left, &mut out)?;
        }
        if rows.is_empty() {
            return Err(BAD_COMMANDS);
        }
        Ok(out)
    }

    fn of_tick(&self, n: u32, before: u32, left: &mut usize) -> Result<Vec<String>, &'static str> {
        if n >= before {
            return Err(BAD_COMMANDS);
        }
        let at = [
            KeyPart::Str(self.job.to_owned()),
            KeyPart::Int(i128::from(n)),
        ];
        let (mut out, mut any, mut failed) = (Vec::new(), false, None);
        self.tables.job_steps().under_while(&at, |_, row| {
            any = true;
            failed = take(&row, left, &mut out).err();
            failed.is_none()
        });
        match (failed, any) {
            (Some(code), _) => Err(code),
            (None, false) => Err(BAD_COMMANDS),
            (None, true) => Ok(out),
        }
    }
}

/// What a tick was handed: its own `outputs`, and the `steps` its job's earlier ticks started.
#[derive(Clone, Copy)]
pub struct Received<'a> {
    pub outputs: &'a [FileMark],
    pub steps: &'a dyn Steps,
}

impl Default for Received<'_> {
    fn default() -> Self {
        Self {
            outputs: &[],
            steps: &NoSteps,
        }
    }
}

/// Judges tick `tick`'s `result` for `job`, which pinned `held`: `received` is what the tick was
/// handed, `pins` the packages the leader pinned for it, and `file` answers the job's file of a content id. Any broken rule is the
/// code the job fails with; the result is no larger than `MAX_COMPUTE_RESULT_BYTES`, as a final is
/// refused past it.
pub fn judge_commands(
    result: &[u8],
    job: &Job,
    held: &[JobPin],
    tick: u32,
    received: Received<'_>,
    pins: &[JobPin],
    file: impl Fn(&str) -> Option<RunInputRef>,
) -> Result<Tick, &'static str> {
    let list: CommandList = serde_json::from_slice(result).map_err(|_| BAD_COMMANDS)?;
    if list.v != 1 {
        return Err(BAD_COMMANDS);
    }
    let pins = new_pins(held, pins, &named_packages(result, &job.runner));
    if pins
        .iter()
        .any(|p| p.refused && job.runs_module(&p.package, &p.version))
    {
        return Err(host::MODULE_NOT_ALLOWED);
    }
    let known: Vec<JobPin> = pins.iter().chain(held).cloned().collect();
    let mut lookups = 0;
    let mut look = |cid: &str| {
        lookups += 1;
        (lookups <= MAX_TICK_LOOKUPS).then(|| file(cid)).flatten()
    };
    let mut tick_out = Tick::default();
    if let Some(cid) = &list.state {
        if !received.outputs.iter().any(|o| &o.id == cid) {
            return Err(BAD_COMMANDS);
        }
        tick_out.state = Some(look(cid).ok_or(BAD_COMMANDS)?);
    }
    let mut names = BTreeSet::new();
    let mut start_inputs_left = MAX_TICK_START_INPUTS;
    for command in list.commands {
        if tick_out.end.is_some() {
            return Err(BAD_COMMANDS);
        }
        match command {
            Command::Start(s) => {
                let fits = tick_out.starts.len() < MAX_TICK_STARTS
                    && step_name_fits(&s.step)
                    && s.fail_fast.as_deref().is_none_or(step_name_fits)
                    && names.insert(s.step.clone())
                    && s.inputs
                        .iter()
                        .filter(|i| matches!(i, Input::File(_)))
                        .count()
                        <= host::MAX_RUN_INPUTS;
                let args = match s.args {
                    Value::Null => Vec::new(),
                    args => args.to_string().into_bytes(),
                };
                if !fits || args.len() > host::MAX_COMPUTE_ARGS_BYTES {
                    return Err(BAD_COMMANDS);
                }
                let mut resolved = job.resolve(&s.method, &known)?;
                resolved.caps = s.limits.cut(resolved.caps).ok_or(BAD_COMMANDS)?;
                let ids = start_inputs(s.inputs, received.steps, tick, &mut start_inputs_left)?;
                let inputs = (ids.iter())
                    .map(|(cid, written)| if *written { look(cid) } else { file(cid) })
                    .collect::<Option<Vec<_>>>();
                // The index, not the runner's step name, names the run: run ids reach the head.
                let index = tick_out.starts.len();
                tick_out.starts.push(JobStep {
                    run: format!("{}{JOB_RUN_MARK}s{tick}.{index}", job.id),
                    step: s.step,
                    method: s.method,
                    resolved,
                    args: Bytes(args),
                    inputs: inputs.ok_or(BAD_COMMANDS)?,
                    fail_fast: s.fail_fast,
                });
            }
            Command::Deliver(d) => {
                let room = tick_out.delivers.len() < MAX_TICK_DELIVERS
                    && job.delivery_count as usize + tick_out.delivers.len() < MAX_JOB_DELIVERIES;
                if !room || !deliver_name_fits(&d.name) {
                    return Err(BAD_COMMANDS);
                }
                let file = look(&d.file).ok_or(BAD_COMMANDS)?;
                tick_out.delivers.push(Delivery {
                    file: Some(file),
                    name: d.name,
                    queued_ms: 0,
                    end: None,
                });
            }
            Command::Finish(FinishCommand {}) => tick_out.end = Some(Ok(())),
            Command::Fail(f) if fail_reason_fits(&f.reason) => tick_out.end = Some(Err(f.reason)),
            Command::Fail(_) => return Err(BAD_COMMANDS),
        }
    }
    if tick_out.end.is_some() && !tick_out.starts.is_empty() {
        return Err(BAD_COMMANDS);
    }
    tick_out.pins = pins.into_iter().filter(|p| !p.refused).collect();
    Ok(tick_out)
}

/// Whether `run` is one of `job`'s ticks, `<job>:t<n>`.
#[must_use]
pub fn is_tick(job: &str, run: &str) -> bool {
    (run.strip_prefix(job))
        .and_then(|rest| rest.strip_prefix(JOB_RUN_MARK))
        .is_some_and(|rest| rest.starts_with('t'))
}

/// The number of tick run `run` of `job`; zero for any other run.
pub(super) fn tick_number(job: &str, run: &str) -> u32 {
    tick_of(job, run).unwrap_or_default()
}

/// The tick `run` is or belongs to when it is one of `job`'s runs, `<job>:t<tick>` or a step.
fn tick_of(job: &str, run: &str) -> Option<u32> {
    let rest = run.strip_prefix(job)?.strip_prefix(JOB_RUN_MARK)?;
    match rest.strip_prefix('t') {
        Some(tick) => tick.parse().ok(),
        None => step_of(job, run).map(|(tick, _)| tick),
    }
}

/// Where `run` falls in `job`'s start order: `(tick, 0)` for a tick, `(tick, index + 1)` for its steps.
pub(super) fn run_position(job: &str, run: &str) -> Option<(u32, u32)> {
    match step_of(job, run) {
        Some((tick, index)) => Some((tick, index.saturating_add(1))),
        None => tick_of(job, run).map(|tick| (tick, 0)),
    }
}

/// The tick and index of `run` when it is one of `job`'s steps, `<job>:s<tick>.<index>`.
pub(super) fn step_of(job: &str, run: &str) -> Option<(u32, u32)> {
    let rest = run.strip_prefix(job)?.strip_prefix(JOB_RUN_MARK)?;
    let (tick, index) = rest.strip_prefix('s')?.split_once('.')?;
    Some((tick.parse().ok()?, index.parse().ok()?))
}

/// How a step's final ends it for the next tick: its outputs only when done, else a fixed code.
fn step_end(entry: &FinalEntry) -> StepEnd {
    let (status, reason) = match entry.outcome {
        FinalOutcome::Done => (StepStatus::Done, None),
        FinalOutcome::Cancelled
        | FinalOutcome::Failed {
            reason: FailedReason::Cancelled,
        } => (StepStatus::Cancelled, None),
        FinalOutcome::Failed { reason } => (StepStatus::Failed, Some(failed_code(reason))),
    };
    let outputs = match status {
        StepStatus::Done => entry.outputs.iter().map(|o| o.id.clone()).collect(),
        _ => Vec::new(),
    };
    StepEnd {
        status,
        reason: reason.map(str::to_owned),
        outputs,
    }
}

/// `end`, its output ids counted toward `job`'s kept ones; one that would pass `max` keeps none
/// and ends `tooManyOutputs`.
pub(super) fn keep_within_bound(job: &mut Job, end: StepEnd, max: usize) -> StepEnd {
    let kept = job.kept_outputs as usize + end.outputs.len();
    if kept > max {
        return StepEnd {
            status: StepStatus::Failed,
            reason: Some(STEP_TOO_MANY_OUTPUTS.to_owned()),
            outputs: Vec::new(),
        };
    }
    job.kept_outputs = u32::try_from(kept).unwrap_or(u32::MAX);
    end
}

/// A failed run's reason as a step's end names it, the log's own spelling.
const fn failed_code(reason: FailedReason) -> &'static str {
    match reason {
        FailedReason::Fuel => "fuel",
        FailedReason::Memory => "memory",
        FailedReason::Trap => "trap",
        FailedReason::AppError => "appError",
        FailedReason::Integrity => "integrity",
        FailedReason::Cancelled => "cancelled",
        FailedReason::Lost => "lost",
        FailedReason::Refused => "refused",
        FailedReason::Timeout => "timeout",
        FailedReason::Quota => "quota",
        FailedReason::NotGranted => "notGranted",
        FailedReason::TooLarge => "tooLarge",
    }
}

/// A step's name: 1 to `MAX_STEP_NAME_BYTES` bytes, with no `.` or `/`.
fn step_name_fits(name: &str) -> bool {
    (1..=MAX_STEP_NAME_BYTES).contains(&name.len()) && !name.contains(['.', '/'])
}

fn deliver_name_fits(name: &str) -> bool {
    (1..=MAX_DELIVER_NAME_BYTES).contains(&name.len()) && !name.contains(['/', '\0'])
}

fn fail_reason_fits(reason: &str) -> bool {
    (1..=MAX_FAIL_REASON_BYTES).contains(&reason.len())
        && reason.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

impl AppMachine {
    /// Starts `job`'s next tick, granted from its budget, and keeps the record; a tick it cannot
    /// start ends the job failed.
    pub(super) fn start_tick(&mut self, tx: &mut StateTx<'_>, ts_ms: u64, mut job: Job) {
        let runner = job.resolve(&job.runner, &self.job_pins(&job.id)).ok();
        let grant = (runner.as_ref()).and_then(|r| job.budget.grant(r.caps));
        let refused = if job.runs >= MAX_JOB_RUNS {
            Some(TOO_MANY_RUNS)
        } else if grant.is_none() {
            Some(BUDGET_EXHAUSTED)
        } else {
            None
        };
        let (Some(runner), Some(grant), None) = (runner, grant, refused) else {
            return self.end_job(job, JobState::Failed, refused, ts_ms);
        };
        let n = job.ticks;
        let steps = self.last_steps(&job.id, n);
        let mut args = json!({ "tick": n, "state": job.state_file.is_some(), "steps": steps });
        if job.resumed_from.is_some() && n == job.resume_tick {
            args["inherited"] = json!(self.inherited_steps(&job.id));
        }
        // The runner reads the document and its state only; steps' outputs stay off its node.
        let inputs = std::iter::once(&job.yaml)
            .chain(&job.state_file)
            .cloned()
            .collect();
        let start = ComputeStart {
            run: format!("{}{JOB_RUN_MARK}t{n}", job.id),
            method: runner.method,
            args: Bytes(args.to_string().into_bytes()),
            inputs,
            caps: grant,
            result_method: String::new(),
            owner: String::new(),
        };
        let pin = (Some(job.id.as_str()), runner.bundle);
        let principal = job.principal.clone();
        if !self.start_run(tx, ts_ms, &principal, &start, pin) {
            return self.end_job(job, JobState::Failed, Some(TICK_NOT_STARTED), ts_ms);
        }
        self.drop_settled_runs(&job.id, n);
        job.budget.hold(grant);
        job.reserve = Units::default();
        job.ticks += 1;
        job.runs += 1;
        let _new = (self.state.component.tables.jobs()).insert(job.id.clone(), job);
    }

    /// A job's run ended: it settles with the job's budget, its outputs become the job's files,
    /// and a tick's command list is judged and followed.
    pub(super) fn end_job_run(
        &mut self,
        tx: &mut StateTx<'_>,
        record: &RunRecord,
        entry: &FinalEntry,
    ) {
        let Some(id) = &record.job else {
            return;
        };
        let Some(mut job) = self.state.component.tables.jobs().get(id) else {
            return self.refund_job(id, entry.charged);
        };
        job.budget.settle(record);
        let mut kept = 0;
        for output in &entry.outputs {
            if self.add_job_output(tx, id, output, &entry.origins.sources, entry.ts_ms) {
                kept += output.size;
            }
        }
        // Another final may have kept the same bytes since this one's leader charged them.
        self.refund_job(id, entry.charged.saturating_sub(kept));
        if let Some(step) = step_of(id, &record.run) {
            return self.end_step(tx, entry, job, step);
        }
        if job.state != JobState::Running {
            let _new = (self.state.component.tables.jobs()).insert(job.id.clone(), job);
            return;
        }
        if record.state != RunState::Done {
            return self.end_job(job, JobState::Failed, Some(RUNNER_FAILED), entry.ts_ms);
        }
        let result = entry.report.as_ref().map_or(&[][..], |r| &r.result[..]);
        let tick = job.ticks.saturating_sub(1);
        let held = self.job_pins(id);
        let steps = StepRows {
            tables: &self.state.component.tables,
            job: id,
        };
        let judged = judge_commands(
            result,
            &job,
            &held,
            tick,
            Received {
                outputs: &entry.outputs,
                steps: &steps,
            },
            &entry.pins,
            |cid| self.job_file(id, cid),
        );
        let commands = match judged {
            Ok(commands) => commands,
            Err(code) => return self.end_job(job, JobState::Failed, Some(code), entry.ts_ms),
        };
        job.state_file = commands.state;
        for delivery in commands.delivers {
            if let Some(file) = &delivery.file {
                self.seal_delivery(&job.id, job.delivery_count, &delivery.name, file);
            }
            let key = (job.id.clone(), job.delivery_count);
            let queued = Delivery {
                queued_ms: entry.ts_ms,
                ..delivery
            };
            let _new = (self.state.component.tables.job_deliveries()).insert(key, queued);
            job.delivery_count += 1;
        }
        self.add_job_pins(&mut job, commands.pins);
        match commands.end {
            Some(Ok(())) => self.end_job(job, JobState::Finished, None, entry.ts_ms),
            Some(Err(reason)) => {
                // A run whose origins were closed leaks no text of its own, only the node's code.
                let closed = entry.origins.closed;
                job.reason = Some(if closed {
                    RUNNER_FAILED.to_owned()
                } else {
                    reason
                });
                self.end_job(job, JobState::Failed, None, entry.ts_ms);
            }
            None if commands.starts.is_empty() => self.start_tick(tx, entry.ts_ms, job),
            None => {
                let runs = u32::try_from(commands.starts.len()).unwrap_or(u32::MAX);
                if job.runs.saturating_add(runs) > MAX_JOB_RUNS {
                    return self.end_job(job, JobState::Failed, Some(TOO_MANY_RUNS), entry.ts_ms);
                }
                job.runs += runs;
                if !self.start_steps(tx, entry.ts_ms, &mut job, tick, commands.starts) {
                    return self.end_job(
                        job,
                        JobState::Failed,
                        Some(STEP_NOT_STARTED),
                        entry.ts_ms,
                    );
                }
                if job.open_steps == 0 {
                    return self.start_tick(tx, entry.ts_ms, job);
                }
                let _new = (self.state.component.tables.jobs()).insert(job.id.clone(), job);
            }
        }
    }

    /// Starts tick `tick`'s `steps` of `job` in start order, each granted from what the budget has
    /// left past the runner's caps, kept for the next tick; one with no grant ends `budget`
    /// unstarted and stops its fail-fast group. False, starting none, when a run id is known.
    fn start_steps(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        job: &mut Job,
        tick: u32,
        steps: Vec<JobStep>,
    ) -> bool {
        if steps.iter().any(|s| self.run_known(&s.run)) {
            return false;
        }
        let mut pool = job.budget;
        if let Ok(runner) = job.resolve(&job.runner, &self.job_pins(&job.id)) {
            pool.hold(runner.caps);
            job.reserve = Units::of(runner.caps);
        }
        let principal = job.principal.clone();
        let mut failed = Vec::new();
        for (index, s) in (0u32..).zip(steps) {
            let end = match pool.grant(s.resolved.caps) {
                Some(grant) => {
                    let start = ComputeStart {
                        run: s.run.clone(),
                        method: s.resolved.method,
                        args: s.args,
                        inputs: s.inputs,
                        caps: grant,
                        result_method: String::new(),
                        owner: String::new(),
                    };
                    let pin = (Some(job.id.as_str()), s.resolved.bundle);
                    if !self.start_run(tx, ts_ms, &principal, &start, pin) {
                        return false;
                    }
                    pool.hold(grant);
                    job.budget.hold(grant);
                    job.open_steps += 1;
                    None
                }
                None => {
                    failed.extend(s.fail_fast.clone());
                    Some(StepEnd {
                        status: StepStatus::Failed,
                        reason: Some(STEP_BUDGET.to_owned()),
                        outputs: Vec::new(),
                    })
                }
            };
            let row = StepRow {
                job: job.id.clone(),
                step: s.step,
                method: s.method,
                run: s.run,
                end,
                fail_fast: s.fail_fast,
            };
            let _new = (self.state.component.tables.job_steps())
                .insert((job.id.clone(), tick, index), row);
        }
        for group in failed {
            self.stop_group(&job.id, tick, &group);
        }
        true
    }

    /// Step `(tick, index)` of `job` ended as `entry` says; the next tick starts when it was the
    /// last of its tick's steps to end.
    fn end_step(
        &mut self,
        tx: &mut StateTx<'_>,
        entry: &FinalEntry,
        mut job: Job,
        (tick, index): (u32, u32),
    ) {
        let key = (job.id.clone(), tick, index);
        let row = self.state.component.tables.job_steps().get(&key);
        if let Some(mut row) = row.filter(|r| r.end.is_none()) {
            let end = keep_within_bound(&mut job, step_end(entry), MAX_JOB_KEPT_OUTPUTS);
            if let (StepStatus::Failed, Some(group)) = (end.status, &row.fail_fast) {
                self.stop_group(&job.id, tick, group);
            }
            row.end = Some(end);
            let _new = self.state.component.tables.job_steps().insert(key, row);
            job.open_steps = job.open_steps.saturating_sub(1);
        }
        if job.state == JobState::Running && job.open_steps == 0 {
            if self.runner_revoked(&job, &entry.pins) {
                return self.end_job(
                    job,
                    JobState::Failed,
                    Some(host::MODULE_NOT_ALLOWED),
                    entry.ts_ms,
                );
            }
            return self.start_tick(tx, entry.ts_ms, job);
        }
        let _new = (self.state.component.tables.jobs()).insert(job.id.clone(), job);
    }

    /// Whether the leader's `pins` refuse `job`'s runner, a package only the submitter's
    /// organization allowed: its next tick must not start.
    fn runner_revoked(&self, job: &Job, pins: &[JobPin]) -> bool {
        let held = self.job_pins(&job.id);
        pins.iter().any(|p| {
            p.refused
                && job.runs_module(&p.package, &p.version)
                && held
                    .iter()
                    .any(|h| h.by_org && h.names(&p.package, &p.version))
        })
    }

    /// Flags for the leader to cancel each step of `job`'s tick `tick` in fail-fast `group` that has
    /// not ended: one of them failed.
    fn stop_group(&self, job: &str, tick: u32, group: &str) {
        let at = [KeyPart::Str(job.to_owned()), KeyPart::Int(i128::from(tick))];
        let mut runs = self.state.component.tables.job_runs();
        for (_, row) in self.state.component.tables.job_steps().under(&at) {
            if row.end.is_some() || row.fail_fast.as_deref() != Some(group) {
                continue;
            }
            if let Some(mut record) = runs.get(&row.run).filter(|r| r.state.is_active()) {
                record.cancel_requested = true;
                let _new = runs.insert(row.run, record);
            }
        }
    }

    /// The names of the steps resumed `job` inherited, each once, in start order.
    fn inherited_steps(&self, job: &str) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for (_, row) in
            (self.state.component.tables.job_steps()).under(&[KeyPart::Str(job.to_owned())])
        {
            if !names.contains(&row.step) {
                names.push(row.step);
            }
        }
        names
    }

    /// How tick `tick - 1`'s steps of `job` ended, in start order, as tick `tick`'s args name
    /// them; their rows stay until the job is released, for later ticks' selectors. A done step
    /// that would pass `MAX_TICK_STEP_OUTPUTS` named outputs, counted in start order, ends `tooManyOutputs`.
    fn last_steps(&self, job: &str, tick: u32) -> Vec<Value> {
        let Some(last) = tick.checked_sub(1) else {
            return Vec::new();
        };
        let prefix = [KeyPart::Str(job.to_owned()), KeyPart::Int(i128::from(last))];
        let rows = self.state.component.tables.job_steps().under(&prefix);
        let (mut steps, mut forwarded) = (Vec::new(), 0);
        for (_, row) in rows {
            let mut end = row.end.unwrap_or(StepEnd {
                status: StepStatus::Failed,
                reason: Some(STEP_NOT_STARTED.to_owned()),
                outputs: Vec::new(),
            });
            if forwarded + end.outputs.len() > MAX_TICK_STEP_OUTPUTS {
                end = StepEnd {
                    status: StepStatus::Failed,
                    reason: Some(STEP_TOO_MANY_OUTPUTS.to_owned()),
                    outputs: Vec::new(),
                };
            }
            forwarded += end.outputs.len();
            steps.push(
                json!({ "status": end.status, "reason": end.reason, "outputs": end.outputs }),
            );
        }
        steps
    }

    /// Deletes `job`'s run records of ticks before `tick - 1`: each ended before the last tick
    /// ran, and the leader settles every ended run before it drives the next tick.
    fn drop_settled_runs(&mut self, job: &str, tick: u32) {
        let mut rows = self.state.component.tables.job_runs();
        let runs = rows.find("job", &[KeyPart::Str(job.to_owned())], None, None);
        for (run, _) in runs {
            if tick_of(job, &run).is_some_and(|t| t.saturating_add(2) <= tick) {
                let _gone = rows.remove(&run);
            }
        }
    }

    /// Ends `job` in `state`, with `code` as its reason when given; it no longer counts as open,
    /// and each of its active runs is told to stop.
    pub(super) fn end_job(
        &mut self,
        mut job: Job,
        state: JobState,
        code: Option<&str>,
        ts_ms: u64,
    ) {
        let was_running = job.state == JobState::Running;
        job.state = state;
        job.ended_ms = ts_ms;
        let head = &mut self.state.component.head;
        head.last_ts_ms = head.last_ts_ms.max(ts_ms);
        if let Some(code) = code {
            job.reason = Some(code.to_owned());
        }
        self.stop_job_runs(&job.id);
        let _was = self.state.component.head.open_jobs.remove(&job.id);
        self.queue_final(&mut job, ts_ms);
        self.release_when_done(&job);
        if was_running {
            self.count_kept(&job, true);
        }
        let _new = (self.state.component.tables.jobs()).insert(job.id.clone(), job);
    }

    /// Flags each of `job`'s active runs for the leader to cancel, reading none of its ended ones.
    fn stop_job_runs(&self, job: &str) {
        let mut rows = self.state.component.tables.job_runs();
        let active = [KeyPart::Str(job.to_owned()), KeyPart::Bool(true)];
        for (run, mut record) in rows.find("job", &active, None, None) {
            if !record.cancel_requested {
                record.cancel_requested = true;
                let _new = rows.insert(run, record);
            }
        }
    }

    /// Records a job run's output as the job's file of that content, pinned while the job keeps
    /// it: whether the file is new to the job.
    fn add_job_output(
        &mut self,
        tx: &mut StateTx<'_>,
        job: &str,
        output: &FileMark,
        taint: &[String],
        ts_ms: u64,
    ) -> bool {
        let id = job_file_id(job, &output.id);
        let (Some((_, mut record)), Some(key)) =
            (BlobRecord::sealed(output, ts_ms), parse_hex32(&id))
        else {
            return false;
        };
        record.file.sources = taint.to_vec();
        let new = (self.state.component.blobs).add_job_file(tx, key, record, ts_ms);
        if new {
            self.pin_files(tx, [&id], 1, ts_ms);
            let _new = (self.state.component.tables.job_files()).insert(id, job.to_owned());
        }
        new
    }

    /// The job's own file of content `cid`: held, and no log.
    pub(super) fn job_file(&self, job: &str, cid: &str) -> Option<RunInputRef> {
        let id = job_file_id(job, cid);
        let record = self.state.component.blobs.records.get(&parse_hex32(&id)?)?;
        (record.file.held && !record.file.log).then(|| RunInputRef {
            id,
            size: record.size,
            sha256: hex::encode(&record.file.sha256.0),
        })
    }

    /// Whether each of `inputs` is one of `job`'s own held files: never an app file or another
    /// job's.
    pub(super) fn holds_job_files(&self, job: &str, inputs: &[RunInputRef]) -> bool {
        let blobs = &self.state.component.blobs.records;
        inputs.iter().all(|i| {
            let record = parse_hex32(&i.id).and_then(|id| blobs.get(&id));
            record.is_some_and(|r| {
                let cid = r.file.content_id();
                r.file.held && !r.file.log && cid.is_some_and(|c| job_file_id(job, &c) == i.id)
            })
        })
    }

    /// Another attempt of a job's run holds one more grant of its budget; false when the budget
    /// cannot hold it. A run of no job always may.
    pub(super) fn hold_job_retry(&mut self, record: &RunRecord) -> bool {
        let tables = &self.state.component.tables;
        let Some(mut job) = record.job.as_ref().and_then(|id| tables.jobs().get(id)) else {
            return true;
        };
        let held = job.retry_room(&record.run).covers(Units::of(record.caps));
        if held {
            job.budget.hold(record.caps);
            let _new = tables.jobs().insert(job.id.clone(), job);
        }
        held
    }

    /// Whether another attempt of `record` fits its job's budget; a run of no job always does.
    #[must_use]
    pub fn job_affords_attempt(&self, record: &RunRecord) -> bool {
        let tables = &self.state.component.tables;
        (record.job.as_ref())
            .and_then(|id| tables.jobs().get(id))
            .is_none_or(|job| job.retry_room(&record.run).covers(Units::of(record.caps)))
    }
}
