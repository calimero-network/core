//! The step machine: a run's steps settle, fail-fast stops the rest, and a run whose steps all
//! settled ends its group. The rules are the node engine's, unchanged.

use std::collections::BTreeMap;

use crate::host::{Host, Units};
use crate::rows::{Head, Meta, RowError, RunState, StepRow, StepStatus};
use crate::Pipelines;

pub const FINISHED_PIPELINE_RUNS_KEPT: usize = 64; // ended run records kept, oldest dropped
pub(crate) const TOO_MANY_FAILURES: &str = "TOO_MANY_FAILURES";
const CANCELLED: &str = "cancelled";

/// A run as one decision holds it: its head and every step row, written back only if changed.
#[derive(Clone, Debug)]
pub(crate) struct Run {
    pub head: Head,
    pub steps: BTreeMap<String, StepRow>,
    loaded: (Head, BTreeMap<String, StepRow>),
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
    pub(crate) fn save(&self, host: &mut impl Host, run: &mut Run) {
        if run.head != run.loaded.0 {
            self.put_head(host, &run.head);
        }
        for (name, row) in &run.steps {
            if run.loaded.1.get(name) != Some(row) {
                self.put_step(host, &run.head.id, name, row);
            }
        }
        run.loaded = (run.head.clone(), run.steps.clone());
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

    /// Moves a run as far as its records allow: stops it when cancelled or failing fast, settles
    /// running steps, and ends it once every step settled.
    pub(crate) fn advance(&self, host: &mut impl Host, meta: &mut Meta, run: &mut Run) {
        if run.head.state != RunState::Running {
            return;
        }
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
        self.settle_running_steps(host, run);
        if run.steps.values().all(|s| s.status.is_settled()) {
            self.end_run(host, meta, run);
        }
    }

    /// Ends a run whose steps all settled, ends its group, and keeps the record among the
    /// finished ones, dropping the oldest past `FINISHED_PIPELINE_RUNS_KEPT`.
    fn end_run(&self, host: &mut impl Host, meta: &mut Meta, run: &mut Run) {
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
                let steps: Vec<_> = dropped.steps.into_iter().collect();
                self.drop_rows(host, &dropped.head, &steps);
            }
        }
    }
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
