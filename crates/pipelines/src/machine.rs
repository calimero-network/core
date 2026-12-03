//! The step machine: a run's steps settle, fail-fast stops the rest, and a run whose steps all
//! settled ends its group. The rules are the node engine's, unchanged.

use std::collections::{BTreeMap, BTreeSet};

use calimero_pipeline::{Limits, Pipeline};
use serde_json::Value;

use crate::host::{Host, Policy, Units};
use crate::rows::{Def, Head, Meta, RowError, RunState, Span, StepRow, StepStatus};
use crate::wave::{shape, Decision, Plan, SELF_MODULE};
use crate::{PipelineError, Pipelines};

pub const FINISHED_PIPELINE_RUNS_KEPT: usize = 64; // ended run records kept, oldest dropped
pub const RESULT_METHOD: &str = "pipelinesOnResult"; // the app method every group's finals call
pub(crate) const TOO_MANY_FAILURES: &str = "TOO_MANY_FAILURES";
const PIPELINE_UNAVAILABLE: &str = "PIPELINE_UNAVAILABLE"; // a step whose run's definition is gone
const CANCELLED: &str = "cancelled";

/// A run as start and retry open it, its definition already checked and its inputs bound.
#[derive(Clone, Debug)]
pub(crate) struct NewRun {
    pub pipeline: Pipeline,
    pub hash: String,
    /// The canonical JSON the hash is of.
    pub json: String,
    /// Each input's refs, declared to the group in name order.
    pub inputs: BTreeMap<String, Vec<String>>,
    pub params: BTreeMap<String, Value>,
    pub caller: String,
    pub max_usage: Option<Units>,
    pub limits: BTreeMap<String, Limits>,
    pub retry_of: Option<String>,
    pub key: Option<String>,
    pub secret_params: BTreeSet<String>,
}

/// A run as one decision holds it: its head and every step row, written back only if changed.
#[derive(Clone, Debug)]
pub(crate) struct Run {
    pub head: Head,
    pub steps: BTreeMap<String, StepRow>,
    pub(crate) loaded: (Head, BTreeMap<String, StepRow>),
}

pub(crate) fn plus(a: Units, b: Units) -> Units {
    Units {
        fuel: a.fuel.saturating_add(b.fuel),
        wall_ms: a.wall_ms.saturating_add(b.wall_ms),
    }
}

impl Run {
    /// How many items of a step may fail: none once the run is being stopped.
    fn allowance(&self, step: &StepRow) -> u32 {
        if self.head.cancel_requested || self.head.stopping {
            0
        } else {
            step.fan.allowed
        }
    }
}

impl Pipelines {
    /// A run's head and its step rows, at most `MAX_STEPS` reads.
    pub(crate) fn load(&self, host: &impl Host, id: &str) -> Result<Option<Run>, RowError> {
        let Some(head) = self.head(host, id)? else {
            return Ok(None);
        };
        let mut steps = BTreeMap::new();
        for name in &head.steps {
            let row = self.step(host, id, name)?.unwrap_or_default();
            let _prev = steps.insert(name.clone(), row);
        }
        let loaded = (head.clone(), steps.clone());
        Ok(Some(Run {
            head,
            steps,
            loaded,
        }))
    }

    /// Writes the rows of `run` that changed since it was loaded.
    pub(crate) fn save(&self, host: &mut impl Host, run: &mut Run) -> Result<(), RowError> {
        crate::events::emit(host, run)?;
        if run.head != run.loaded.0 {
            self.put_head(host, &run.head)?;
        }
        for (name, row) in &run.steps {
            if run.loaded.1.get(name) != Some(row) {
                self.put_step(host, &run.head.id, name, row)?;
            }
        }
        run.loaded = (run.head.clone(), run.steps.clone());
        Ok(())
    }

    /// Ends a running step whose runs are all recorded and either all started or no longer
    /// going to be; it succeeds only if every run started and its failures stay within the
    /// allowance. Past the allowance it cancels the step's runs still going.
    pub(crate) fn settle_step(&self, host: &mut impl Host, run: &mut Run, name: &str) {
        let Some(step) = run.steps.get(name) else {
            return;
        };
        if step.status != StepStatus::Running {
            return;
        }
        let allowed = run.allowance(step);
        let over = step.failed_items > allowed;
        let stopped = over || step.capped || run.head.cancel_requested || run.head.stopping;
        if over {
            // A group already ended or cancelling has no run of this label left to stop.
            let _done = host.cancel_label(&run.head.id, name);
        }
        let complete = step.started == step.fan.total;
        if step.finished != step.started || !(complete || stopped) {
            return;
        }
        let ok = complete && !over;
        let reason = if over && step.fan.allowed > 0 && allowed > 0 {
            Some(TOO_MANY_FAILURES.to_owned())
        } else {
            step.reason
                .clone()
                .or_else(|| (!complete).then(|| CANCELLED.to_owned()))
        };
        if let Some(step) = run.steps.get_mut(name) {
            step.status = if ok {
                StepStatus::Succeeded
            } else {
                StepStatus::Failed
            };
            step.reason = if ok { None } else { reason };
        }
    }

    fn settle_running_steps(&self, host: &mut impl Host, run: &mut Run) {
        let running: Vec<String> = run
            .steps
            .iter()
            .filter(|(_, s)| s.status == StepStatus::Running)
            .map(|(n, _)| n.clone())
            .collect();
        for name in running {
            self.settle_step(host, run, &name);
        }
    }

    /// The definition and params a run's next decisions need; `None` when its definition is gone.
    fn plan(&self, host: &impl Host, run: &Run) -> Result<Option<Plan>, RowError> {
        let Some(def) = self.def(host, &run.head.hash)? else {
            return Ok(None);
        };
        let pipeline = serde_json::from_str(&def.json).map_err(|_| RowError::Corrupt)?;
        let params = self
            .params(host, &run.head.id)?
            .into_iter()
            .map(|(k, v)| Ok((k, serde_json::from_str(&v).map_err(|_| RowError::Corrupt)?)))
            .collect::<Result<_, RowError>>()?;
        Ok(Some(Plan { pipeline, params }))
    }

    /// Fail-fast and cancel: once the run is stopping, pending steps end cancelled.
    fn stop_if_failing(&self, host: &mut impl Host, run: &mut Run) {
        let failed = run.steps.values().any(|s| s.status == StepStatus::Failed);
        if run.head.fail_fast && failed && !run.head.stopping && !run.head.cancel_requested {
            run.head.stopping = true;
            // A group the node already ended or is cancelling has nothing left to stop.
            let _done = host.cancel_group(&run.head.id);
        }
        if run.head.cancel_requested || run.head.stopping {
            for step in run.steps.values_mut() {
                if step.status == StepStatus::Pending {
                    step.status = StepStatus::Cancelled;
                }
            }
        }
    }

    /// A pending step whose needs all settled: upstream failed, skipped, failed with a code, or
    /// running with its fan-out.
    fn start_step(&self, host: &mut impl Host, run: &mut Run, plan: &Plan, name: &str) {
        let Some(step) = plan.pipeline.steps.get(name) else {
            self.fail_running(host, run, name, "BAD_REF");
            return;
        };
        let needs: Vec<StepStatus> = step
            .needs
            .iter()
            .filter_map(|n| run.steps.get(n).map(|r| r.status))
            .collect();
        let broken = needs.iter().any(|s| {
            matches!(
                s,
                StepStatus::Failed | StepStatus::UpstreamFailed | StepStatus::Cancelled
            )
        });
        let ready = needs.len() == step.needs.len() && needs.iter().all(|s| s.is_ok());
        let shaped = if broken {
            Err(StepStatus::UpstreamFailed)
        } else if !ready {
            return;
        } else {
            match shape(host, plan, run, name) {
                Err(code) => {
                    self.fail_running(host, run, name, code);
                    return;
                }
                Ok(None) => Err(StepStatus::Skipped),
                Ok(Some(shape)) => Ok(shape),
            }
        };
        let Some(row) = run.steps.get_mut(name) else {
            return;
        };
        match shaped {
            Err(status) => row.status = status,
            Ok((fan, unit)) => {
                row.status = StepStatus::Running;
                row.fan = fan;
                row.unit = unit;
            }
        }
    }

    /// Moves a run as far as its records allow, iterated until no step changes: stops it when
    /// cancelled or failing fast, starts ready steps and next waves, settles running steps, and
    /// ends it once every step settled.
    pub(crate) fn advance(
        &self,
        host: &mut impl Host,
        meta: &mut Meta,
        run: &mut Run,
        d: &mut Decision,
    ) -> Result<(), RowError> {
        if run.head.state != RunState::Running {
            return Ok(());
        }
        let needs_plan = run.steps.values().any(|s| {
            s.status == StepStatus::Pending
                || (s.status == StepStatus::Running && s.started < s.fan.total)
        });
        let plan = if needs_plan {
            self.plan(host, run)?
        } else {
            None
        };
        let mut waved = BTreeSet::new();
        loop {
            let before = statuses(run);
            self.stop_if_failing(host, run);
            for name in run.head.steps.clone() {
                let row = run.steps.get(&name).cloned().unwrap_or_default();
                let Some(plan) = &plan else {
                    let left = row.status == StepStatus::Running && row.started < row.fan.total;
                    if row.status == StepStatus::Pending || left {
                        self.fail_running(host, run, &name, PIPELINE_UNAVAILABLE);
                    }
                    continue;
                };
                if row.status == StepStatus::Pending {
                    self.start_step(host, run, plan, &name);
                }
                let running = run.steps.get(&name).map(|r| r.status) == Some(StepStatus::Running);
                if running && waved.insert(name.clone()) {
                    self.wave(host, meta, run, (plan, &name), d)?;
                }
            }
            self.settle_running_steps(host, run);
            if statuses(run) == before {
                break;
            }
        }
        if run.steps.values().all(|s| s.status.is_settled()) {
            self.end_run(host, meta, run)?;
        }
        Ok(())
    }

    /// Opens a run: its group, its rows and its first waves, in this one decision.
    pub(crate) fn open(&self, host: &mut impl Host, new: NewRun) -> Result<String, PipelineError> {
        let mut meta = self.meta(host)?;
        self.writable(&meta)?;
        let p = &new.pipeline;
        let mut declared = Vec::new();
        let mut inputs = BTreeMap::new();
        for (name, refs) in &new.inputs {
            let from = u32::try_from(declared.len()).unwrap_or(u32::MAX);
            let count = u32::try_from(refs.len()).unwrap_or(u32::MAX);
            let _prev = inputs.insert(name.clone(), Span { from, count });
            declared.extend(refs.iter().cloned());
        }
        let modules: BTreeSet<String> = p
            .steps
            .values()
            .filter_map(|s| s.module.clone().or_else(|| p.module.clone()))
            .filter(|m| m != SELF_MODULE)
            .collect();
        let policy = Policy {
            max_usage: new.max_usage,
            final_labels: p.final_steps().into_iter().collect(),
            modules: modules.into_iter().collect(),
            definition: new.hash.clone(),
            inputs: declared,
            result_method: RESULT_METHOD.to_owned(),
            pin_from: new.retry_of.clone(),
        };
        let id = host
            .create_group(&policy)
            .map_err(|r| PipelineError::new(r.code(), "the node refused the run's group"))?;
        let mut def = self.def(host, &new.hash)?.unwrap_or_else(|| Def {
            json: new.json.clone(),
            refs: 0,
        });
        def.refs += 1;
        self.put_def(host, &new.hash, &def)?;
        let params = new
            .params
            .iter()
            .map(|(k, v)| (k.clone(), v.to_string()))
            .collect();
        self.put_params(host, &id, &params)?;
        self.put_inputs(host, &id, &new.inputs)?;
        let head = Head {
            id: id.clone(),
            pipeline: p.name.clone(),
            hash: new.hash,
            caller: new.caller,
            start_ts_ms: host.now_ms(),
            fail_fast: p.fail_fast,
            steps: p.steps.keys().cloned().collect(),
            final_steps: p.final_steps(),
            inputs,
            limits: new.limits,
            retry_of: new.retry_of,
            key: new.key,
            secret_params: new.secret_params,
            max_usage: new.max_usage,
            ..Head::default()
        };
        let steps = p
            .steps
            .keys()
            .map(|n| (n.clone(), StepRow::default()))
            .collect();
        let mut run = Run {
            loaded: (Head::default(), BTreeMap::new()),
            head,
            steps,
        };
        meta.active.push(id.clone());
        self.progress(host, &mut meta, &mut run, &mut Decision::call())?;
        self.put_meta(host, &mut meta)?;
        Ok(id)
    }

    /// Ends a run whose steps all settled, ends its group, and keeps the record among the
    /// finished ones, dropping the oldest past `FINISHED_PIPELINE_RUNS_KEPT`.
    fn end_run(
        &self,
        host: &mut impl Host,
        meta: &mut Meta,
        run: &mut Run,
    ) -> Result<(), RowError> {
        let state = RunState::of(run);
        run.head.state = state;
        run.head.end_ts_ms = Some(host.now_ms());
        let ok = matches!(state, RunState::Succeeded | RunState::SucceededWithFailures);
        // A cancelled group ends itself with its last run; its end needs no call.
        let _done = host.end_group(&run.head.id, ok, state.code());
        meta.active.retain(|id| *id != run.head.id);
        let _was = meta.waiting.remove(&run.head.id);
        meta.finished.push_back(run.head.id.clone());
        while meta.finished.len() > FINISHED_PIPELINE_RUNS_KEPT {
            let Some(old) = meta.finished.pop_front() else {
                break;
            };
            if let Ok(Some(dropped)) = self.load(host, &old) {
                self.release_def(host, &dropped.head.hash)?;
                let steps: Vec<_> = dropped.steps.into_iter().collect();
                self.drop_rows(host, &dropped.head, &steps)?;
            }
        }
        Ok(())
    }
}

impl Pipelines {
    /// One run fewer names the definition; the last one deletes it.
    fn release_def(&self, host: &mut impl Host, hash: &str) -> Result<(), RowError> {
        let Ok(Some(mut def)) = self.def(host, hash) else {
            return Ok(());
        };
        def.refs = def.refs.saturating_sub(1);
        if def.refs == 0 {
            self.remove_def(host, hash)
        } else {
            self.put_def(host, hash, &def)
        }
    }
}

fn statuses(run: &Run) -> Vec<StepStatus> {
    run.steps.values().map(|s| s.status).collect()
}

impl RunState {
    fn code(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::SucceededWithFailures => "succeededWithFailures",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// The state a run whose steps all settled ends in.
    fn of(run: &Run) -> Self {
        let steps = || run.steps.values();
        if steps().all(|s| s.status.is_ok()) {
            if steps().any(|s| s.failed_items > 0) {
                Self::SucceededWithFailures
            } else {
                Self::Succeeded
            }
        } else if run.head.cancel_requested {
            Self::Cancelled
        } else {
            Self::Failed
        }
    }
}
