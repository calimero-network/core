//! Compute runs, from both sides.
//!
//! - Inside a run (an action carrying a [`crate::ComputeCtx`]): the WIT `job` interface
//!   (`compute_run_id`, `compute_inputs`, `compute_progress`) and the cap on the result.
//! - From a logged write: `runs.start` and `runs.cancel`, recorded on the outcome and
//!   applied with the entry; the node's [`Runs`](crate::Runs) provider holds the app's
//!   active runs.

use super::{args_hash, HostCore};
use crate::abi::{ComputeCaps, MethodKind};
use crate::runs::{
    ActiveRun, RunInput, StartedRun, MAX_ACTIVE_RUNS, MAX_COMPUTE_ARGS_BYTES, MAX_RUN_INPUTS,
    MAX_RUN_INPUT_BYTES, MAX_STARTS_PER_RUN, NOT_A_COMPUTE_METHOD, NO_ACTIVE_RUN,
    NO_COMPUTE_COMPONENT, RUN_ARGS_TOO_LARGE, RUN_DUPLICATE_INPUT, RUN_INPUTS_TOO_LARGE,
    RUN_INPUT_MISSING, RUN_RECORDS_UNREADABLE, RUN_TOO_MANY_ACTIVE, RUN_TOO_MANY_INPUTS,
    RUN_TOO_MANY_STARTS,
};
use crate::types::{HostDenied, Status, TrapKind};

/// Bytes of a compute run's result; it travels in a log entry.
pub const MAX_COMPUTE_RESULT_BYTES: usize = 64 * 1024;
/// Bytes of a progress step label; longer ones are cut.
pub const MAX_PROGRESS_STEP_BYTES: usize = 128;
const RESULT_TOO_LARGE: &str = "result too large";
const NOT_A_COMPUTE_RUN: &str = "progress is only for compute runs";

impl HostCore {
    // --- inside a compute run ----------------------------------------------------------

    /// The run's id; none outside a compute run.
    #[must_use]
    pub fn compute_run_id(&self) -> Option<String> {
        self.inv.compute.as_ref().map(|run| run.run_id.clone())
    }

    /// The files the run may read; empty outside a compute run.
    #[must_use]
    pub fn compute_inputs(&self) -> Vec<String> {
        self.inv
            .compute
            .as_ref()
            .map_or_else(Vec::new, |run| run.inputs.clone())
    }

    /// Reports progress: `percent` is capped at 100 and `step` cut to
    /// `MAX_PROGRESS_STEP_BYTES` on a character boundary. Compute runs only; never logged.
    pub fn compute_progress(&mut self, percent: u8, step: &str) -> Result<(), HostDenied> {
        if !self.is_compute() {
            return Err(HostDenied::new(NOT_A_COMPUTE_RUN));
        }
        let end = step.floor_char_boundary(MAX_PROGRESS_STEP_BYTES);
        if let Some(progress) = &self.progress {
            progress(percent.min(100), &step[..end]);
        }
        Ok(())
    }

    /// A compute run's result, or an app error whose code and message together are, over
    /// [`MAX_COMPUTE_RESULT_BYTES`] ends the run `Trap(HostDenied, "result too large")`;
    /// any other run's status and result pass unchanged.
    pub(super) fn cap_compute_result(&self, status: Status, result: Vec<u8>) -> (Status, Vec<u8>) {
        let reported = match &status {
            Status::Ok => result.len(),
            Status::AppError { code, message } => code.len().saturating_add(message.len()),
            Status::Trap { .. } => 0,
        };
        if !self.is_compute() || reported <= MAX_COMPUTE_RESULT_BYTES {
            return (status, result);
        }
        (
            super::trap(TrapKind::HostDenied, RESULT_TOO_LARGE),
            Vec::new(),
        )
    }

    // --- starting and cancelling runs --------------------------------------------------

    /// Starts a compute run, or answers the active run that is the same (method, arguments and
    /// inputs). Logged writes only; the run exists once the entry that records it applies.
    pub fn compute_start(
        &mut self,
        method: &str,
        args: &[u8],
        inputs: &[String],
    ) -> Result<Result<String, String>, HostDenied> {
        let (caps, files) = match self.run_spec("runs.start", method, args, inputs)? {
            Ok(spec) => spec,
            Err(e) => return Ok(Err(e.to_owned())),
        };
        let wanted = ActiveRun {
            run: String::new(),
            method: method.to_owned(),
            args_sha256: args_hash(args),
            inputs: inputs.to_vec(),
            cancel_requested: false,
            group: None,
        };
        if let Some(same) = self.same_run(&wanted)? {
            return Ok(Ok(same));
        }
        if let Some(full) = self.start_room()? {
            return Ok(Err(full.to_owned()));
        }
        let run = self.unique_id()?;
        self.starts.push(StartedRun {
            run: run.clone(),
            method: method.to_owned(),
            args: args.to_vec(),
            inputs: files,
            caps,
            group: None,
            group_inputs: Vec::new(),
            splices: Vec::new(),
        });
        Ok(Ok(run))
    }

    /// The checks every start makes: a logged write, a compute method of the app's component,
    /// arguments and inputs within bounds. The method's caps and the inputs' marks.
    pub(super) fn run_spec(
        &mut self,
        what: &str,
        method: &str,
        args: &[u8],
        inputs: &[String],
    ) -> Result<Result<(ComputeCaps, Vec<RunInput>), &'static str>, HostDenied> {
        self.burn_bytes(
            inputs
                .iter()
                .fold(method.len().saturating_add(args.len()), |n, i| {
                    n.saturating_add(i.len())
                }),
        );
        if !self.is_logged_write() {
            return Err(self.denied(what));
        }
        if !self.compute_component {
            return Ok(Err(NO_COMPUTE_COMPONENT));
        }
        let Some(MethodKind::Compute(caps)) = self.abi.methods.get(method).map(|m| m.kind.clone())
        else {
            return Ok(Err(NOT_A_COMPUTE_METHOD));
        };
        if args.len() > MAX_COMPUTE_ARGS_BYTES {
            return Ok(Err(RUN_ARGS_TOO_LARGE));
        }
        if inputs.len() > MAX_RUN_INPUTS {
            return Ok(Err(RUN_TOO_MANY_INPUTS));
        }
        Ok(self.run_inputs(inputs).map(|files| (caps, files)))
    }

    /// The refusal of one more start when this run or the app has no room for it.
    pub(super) fn start_room(&mut self) -> Result<Option<&'static str>, HostDenied> {
        if self.starts.len() >= MAX_STARTS_PER_RUN {
            return Ok(Some(RUN_TOO_MANY_STARTS));
        }
        if self.active_runs()?.len() + self.starts.len() >= MAX_ACTIVE_RUNS {
            return Ok(Some(RUN_TOO_MANY_ACTIVE));
        }
        Ok(None)
    }

    /// Asks for an active run to be cancelled. Logged writes only; recorded, not applied.
    pub fn compute_cancel(&mut self, run: &str) -> Result<Result<(), String>, HostDenied> {
        if !self.is_logged_write() {
            return Err(self.denied("runs.cancel"));
        }
        let group = match self.active_runs()?.iter().find(|r| r.run == run) {
            None => return Ok(Err(NO_ACTIVE_RUN.to_owned())),
            Some(active) => active.group.clone(),
        };
        // A group's run is cancelled only by who may act on the group, else it is not there.
        if let Some(group) = group {
            let info = (self.runs.group(&group))
                .map_err(|_| HostDenied::new(crate::groups::GROUP_RECORDS_UNREADABLE))?;
            if !info.is_some_and(|g| self.may_act_on(&group, &g)) {
                return Ok(Err(NO_ACTIVE_RUN.to_owned()));
            }
        }
        if !self.cancels.iter().any(|c| c == run) {
            self.cancels.push(run.to_owned());
        }
        Ok(Ok(()))
    }

    /// The inputs of a new run as its record keeps them: each one of the app's files, named
    /// once, within [`MAX_RUN_INPUT_BYTES`] together.
    fn run_inputs(&self, inputs: &[String]) -> Result<Vec<RunInput>, &'static str> {
        let mut files: Vec<RunInput> = Vec::with_capacity(inputs.len());
        let mut total = 0u64;
        for id in inputs {
            if files.iter().any(|f| &f.id == id) {
                return Err(RUN_DUPLICATE_INPUT);
            }
            let Some(info) = self.provider.info(id) else {
                return Err(RUN_INPUT_MISSING);
            };
            total = total.saturating_add(info.size);
            files.push(RunInput {
                id: id.clone(),
                size: info.size,
                sha256: info.sha256,
            });
        }
        if total > MAX_RUN_INPUT_BYTES {
            return Err(RUN_INPUTS_TOO_LARGE);
        }
        Ok(files)
    }

    /// The id of an active run, or one this run started, that does the same job as
    /// `wanted`; a run being cancelled is no one's answer.
    fn same_run(&mut self, wanted: &ActiveRun) -> Result<Option<String>, HostDenied> {
        let started: Vec<ActiveRun> = self.starts.iter().map(StartedRun::to_active).collect();
        let cancelled = self.cancels.clone();
        Ok(self
            .active_runs()?
            .iter()
            .chain(&started)
            .filter(|r| !r.cancel_requested && !cancelled.contains(&r.run))
            .find(|r| r.same_job(wanted))
            .map(|r| r.run.clone()))
    }

    /// The app's active runs, asked of the provider once per invocation.
    fn active_runs(&mut self) -> Result<&[ActiveRun], HostDenied> {
        if self.active.is_none() {
            let active = self
                .runs
                .active()
                .map_err(|_| HostDenied::new(RUN_RECORDS_UNREADABLE))?;
            self.active = Some(active);
        }
        Ok(self.active.as_deref().unwrap_or_default())
    }
}
