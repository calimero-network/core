//! Compute runs: what a `#[app::compute]` method sees of its run (its id, the files it may read
//! and a way to report progress), and how a call, timer or init starts and cancels runs.
//! Outside a compute run there is no run and no input; `start` and `cancel` work only in a
//! logged write.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::blob::BlobRef;
use crate::error::{AppError, Result};
use crate::AbiType;

// The node's own limits on a start and on a job runner's command list, so a runner checks the same.
pub use calimero_app_wit::jobs::{
    MAX_DELIVER_NAME_BYTES, MAX_FAIL_REASON_BYTES, MAX_INHERITED_OUTPUTS, MAX_INHERITED_STEPS,
    MAX_JOB_DELIVERIES, MAX_JOB_KEPT_OUTPUTS, MAX_JOB_RUNS, MAX_START_INPUTS, MAX_STEP_NAME_BYTES,
    MAX_TICK_DELIVERS, MAX_TICK_LOOKUPS, MAX_TICK_STARTS, MAX_TICK_START_INPUTS,
    MAX_TICK_STEP_OUTPUTS,
};
pub use calimero_app_wit::{MAX_COMPUTE_ARGS_BYTES, MAX_RUN_INPUTS};

/// The id of a compute run: opaque, safe to store and to send in JSON.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, AbiType)]
#[serde(transparent)]
pub struct RunId(String);

impl RunId {
    /// The id as the host spells it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for RunId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// The compute world has `job` and no `runs`; the app world the reverse. A call the build's
// world lacks is a stub: a trap for `start` and `cancel`, never emitted as an import.
#[cfg(all(target_arch = "wasm32", calimero_compute))]
mod backend {
    use crate::bindings::calimero::app::job;

    pub fn run_id() -> Option<String> {
        job::run_id()
    }

    pub fn inputs() -> Vec<String> {
        job::inputs()
    }

    pub fn progress(percent: u8, step: &str) {
        job::progress(percent, step);
    }

    pub fn start(_method: &str, _args: &[u8], _inputs: &[String]) -> Result<String, String> {
        core::arch::wasm32::unreachable()
    }

    pub fn cancel(_run: &str) -> Result<(), String> {
        core::arch::wasm32::unreachable()
    }

    pub fn submit_job(_job: super::JobSubmit<'_>) -> Result<String, String> {
        core::arch::wasm32::unreachable()
    }

    pub fn job_status(_id: &str) -> Result<super::JobStatus, String> {
        core::arch::wasm32::unreachable()
    }

    pub fn cancel_job(_id: &str) -> Result<(), String> {
        core::arch::wasm32::unreachable()
    }

    pub fn job_receipt(_id: &str, _evidence: bool) -> Result<String, String> {
        core::arch::wasm32::unreachable()
    }

    pub fn release_job(_id: &str) -> Result<(), String> {
        core::arch::wasm32::unreachable()
    }

    pub fn resume_job(_id: &str, _max_usage: Option<(u64, u64)>) -> Result<String, String> {
        core::arch::wasm32::unreachable()
    }

    pub fn job_reason(_id: &str) -> Result<Option<String>, String> {
        core::arch::wasm32::unreachable()
    }
}

#[cfg(all(target_arch = "wasm32", not(calimero_compute)))]
mod backend {
    use crate::bindings::calimero::app::runs;

    pub fn run_id() -> Option<String> {
        None
    }

    pub fn inputs() -> Vec<String> {
        Vec::new()
    }

    pub fn progress(_percent: u8, _step: &str) {}

    pub fn start(method: &str, args: &[u8], inputs: &[String]) -> Result<String, String> {
        runs::start(method, args, inputs)
    }

    pub fn cancel(run: &str) -> Result<(), String> {
        runs::cancel(run)
    }

    pub fn submit_job(job: super::JobSubmit<'_>) -> Result<String, String> {
        use crate::bindings::calimero::app::jobs;
        jobs::submit(&jobs::Submission {
            runner: job.runner.to_owned(),
            yaml: job.yaml.id(),
            inputs: job.inputs.iter().map(crate::blob::BlobRef::id).collect(),
            max_usage: (job.max_usage).map(|(fuel, wall_ms)| jobs::Units { fuel, wall_ms }),
        })
    }

    pub fn job_status(id: &str) -> Result<super::JobStatus, String> {
        use crate::bindings::calimero::app::jobs;
        let s = jobs::status(id)?;
        Ok(super::JobStatus {
            state: match s.state {
                jobs::JobState::Running => super::JobState::Running,
                jobs::JobState::Finished => super::JobState::Finished,
                jobs::JobState::Failed => super::JobState::Failed,
                jobs::JobState::Cancelled => super::JobState::Cancelled,
            },
            used: (s.used.fuel, s.used.wall_ms),
            delivered: s.delivered,
        })
    }

    pub fn cancel_job(id: &str) -> Result<(), String> {
        crate::bindings::calimero::app::jobs::cancel(id)
    }

    pub fn job_receipt(id: &str, evidence: bool) -> Result<String, String> {
        crate::bindings::calimero::app::jobs::receipt(id, evidence)
    }

    pub fn release_job(id: &str) -> Result<(), String> {
        crate::bindings::calimero::app::jobs::release(id)
    }

    pub fn resume_job(id: &str, max_usage: Option<(u64, u64)>) -> Result<String, String> {
        use crate::bindings::calimero::app::jobs;
        let max_usage = max_usage.map(|(fuel, wall_ms)| jobs::Units { fuel, wall_ms });
        jobs::resume(id, max_usage)
    }

    pub fn job_reason(id: &str) -> Result<Option<String>, String> {
        crate::bindings::calimero::app::jobs::reason(id)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod backend {
    pub fn run_id() -> Option<String> {
        None
    }

    pub fn inputs() -> Vec<String> {
        Vec::new()
    }

    pub fn progress(_percent: u8, _step: &str) {}

    pub fn start(_method: &str, _args: &[u8], _inputs: &[String]) -> Result<String, String> {
        Err("compute runs need a node".to_owned())
    }

    pub fn cancel(_run: &str) -> Result<(), String> {
        Err("compute runs need a node".to_owned())
    }

    pub fn submit_job(_job: super::JobSubmit<'_>) -> Result<String, String> {
        Err("jobs need a node".to_owned())
    }

    pub fn job_status(_id: &str) -> Result<super::JobStatus, String> {
        Err("jobs need a node".to_owned())
    }

    pub fn cancel_job(_id: &str) -> Result<(), String> {
        Err("jobs need a node".to_owned())
    }

    pub fn job_receipt(_id: &str, _evidence: bool) -> Result<String, String> {
        Err("jobs need a node".to_owned())
    }

    pub fn release_job(_id: &str) -> Result<(), String> {
        Err("jobs need a node".to_owned())
    }

    pub fn resume_job(_id: &str, _max_usage: Option<(u64, u64)>) -> Result<String, String> {
        Err("jobs need a node".to_owned())
    }

    pub fn job_reason(_id: &str) -> Result<Option<String>, String> {
        Err("jobs need a node".to_owned())
    }
}

/// The id of this run; none outside a compute run.
pub fn run_id() -> Option<String> {
    backend::run_id()
}

/// The files this run may open, in the order the app gave them.
pub fn inputs() -> Vec<BlobRef> {
    backend::inputs()
        .iter()
        .filter_map(|id| BlobRef::parse(id))
        .collect()
}

/// Reports progress: `percent` is capped at 100 and `step` cut at 128 bytes. The node shows the
/// last report; it is never logged.
pub fn progress(percent: u8, step: &str) {
    backend::progress(percent, step);
}

/// Starts the compute method `method` on `inputs` and answers the run's id; the run exists once
/// the call commits. The same active run (method, arguments, inputs) is answered, not a second.
pub fn start<A: Serialize + ?Sized>(method: &str, args: &A, inputs: &[BlobRef]) -> Result<RunId> {
    let args = match serde_json::to_value(args).map_err(|e| fail(e.to_string()))? {
        serde_json::Value::Null => Vec::new(),
        value => value.to_string().into_bytes(),
    };
    let inputs: Vec<String> = inputs.iter().map(BlobRef::id).collect();
    backend::start(method, &args, &inputs)
        .map(RunId)
        .map_err(fail)
}

/// A job to submit: `runner` names a compute method of this app, `yaml` and `inputs` are files
/// it holds, and `max_usage` (fuel, wall milliseconds) lowers the budget the call's caller stated.
#[derive(Clone, Copy, Debug)]
pub struct JobSubmit<'a> {
    pub runner: &'a str,
    pub yaml: &'a BlobRef,
    pub inputs: &'a [BlobRef],
    pub max_usage: Option<(u64, u64)>,
}

/// Where a job is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Running,
    Finished,
    Failed,
    Cancelled,
}

/// A job's state, what its runs used (fuel, wall milliseconds) and the files it delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobStatus {
    pub state: JobState,
    pub used: (u64, u64),
    pub delivered: u32,
}

/// Submits a job under the budget the call's caller stated; answers its id once the call
/// commits, or the node's refusal code.
pub fn submit_job(job: JobSubmit<'_>) -> std::result::Result<String, String> {
    backend::submit_job(job)
}

/// Job `id`'s status, or the node's refusal code.
pub fn job_status(id: &str) -> std::result::Result<JobStatus, String> {
    backend::job_status(id)
}

/// Cancels job `id`, which the call's caller submitted and is still running; its pending
/// deliveries still go out. The node's refusal code otherwise.
pub fn cancel_job(id: &str) -> std::result::Result<(), String> {
    backend::cancel_job(id)
}

/// Resumes job `id`, which failed or was cancelled and which the call's caller submitted or whose
/// app it owns, as a new job with its runner, pins and files and its done steps; the runner's
/// first tick lists them as `inherited`. Its budget is the one the call's caller stated, lowered
/// by `max_usage` (fuel, wall milliseconds). Answers the new id, or the node's refusal code.
pub fn resume_job(id: &str, max_usage: Option<(u64, u64)>) -> std::result::Result<String, String> {
    backend::resume_job(id, max_usage)
}

/// The signed receipt of an ended job as JSON, or the node's refusal code; in a view only.
pub fn job_receipt(id: &str, evidence: bool) -> std::result::Result<String, String> {
    backend::job_receipt(id, evidence)
}

/// Lets go of the caller's ended job: the node frees the files and state a resume needs; its
/// receipt, status and reason stay 90 days. Only its submitter, in a logged write.
pub fn release_job(id: &str) -> std::result::Result<(), String> {
    backend::release_job(id)
}

/// Why job `id` failed or was cancelled (a node code such as `EXPIRED`, or its runner's own
/// reason); none while it runs or once it finished. The node's refusal code otherwise.
pub fn job_reason(id: &str) -> std::result::Result<Option<String>, String> {
    backend::job_reason(id)
}

/// Asks for an active run to end: its result method then receives a cancelled outcome.
pub fn cancel(run: &RunId) -> Result<()> {
    backend::cancel(run.as_str()).map_err(fail)
}

/// How a compute run ended, as its result method is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, AbiType)]
#[serde(rename_all = "lowercase")]
pub enum ComputeStatus {
    Done,
    Failed,
    Cancelled,
}

/// A file a run wrote: its reference, plaintext size and plaintext SHA-256 (hex).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, AbiType)]
pub struct ComputeOutput {
    pub id: BlobRef,
    #[serde(with = "crate::json::u64_str")]
    pub size: u64,
    pub sha256: String,
}

/// What a run cost.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct ComputeUsage {
    pub cpu_seconds: f64,
    pub gib_seconds: f64,
    #[serde(with = "crate::json::u64_str")]
    pub fuel: u64,
}

/// The outcome a `#[app::compute_result]` method takes as its one parameter. `reason` names the
/// failure as the run's record does, or `origins-closed` for a done run whose result was withheld;
/// `result` is the method's return as base64, set only when done and not withheld.
#[derive(Clone, Debug, PartialEq, Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct ComputeOutcome {
    pub run: RunId,
    pub method: String,
    pub attempt: u32,
    pub status: ComputeStatus,
    pub reason: Option<String>,
    pub result: Option<String>,
    pub outputs: Vec<ComputeOutput>,
    pub usage: ComputeUsage,
}

/// What a `#[app::job_delivery]` method takes as its one parameter: which file of which job this
/// is, and who submitted the job. The file is the one ref `files::received()` lists. A job's
/// final delivery, queued once after it ended and every file delivery resolved, has no file
/// and carries `end`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct JobDelivery {
    pub job: String,
    pub index: u32,
    pub name: String,
    pub submitter: String,
    pub via: Option<String>,
    #[serde(default)]
    pub end: Option<JobEnd>,
}

/// How a job ended: `state` is `finished`, `failed` or `cancelled`; `delivered` and `dropped`
/// count its file deliveries acknowledged and dead-lettered, `dropped_codes` the codes of the latter.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct JobEnd {
    pub state: String,
    pub reason: Option<String>,
    pub delivered: u32,
    pub dropped: u32,
    pub dropped_codes: Vec<String>,
}

fn fail(message: String) -> AppError {
    AppError::with_fields("Compute", json!({ "message": message }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outcome_reads_the_nodes_json() {
        let outcome: ComputeOutcome = serde_json::from_value(json!({
            "run": "r1", "method": "digest", "attempt": 2, "status": "failed", "reason": "fuel",
            "result": null,
            "outputs": [{ "id": "ab".repeat(32), "size": "12", "sha256": "cd" }],
            "usage": { "cpuSeconds": 1.5, "gibSeconds": 0.25, "fuel": "99" },
        }))
        .unwrap();
        assert_eq!(outcome.status, ComputeStatus::Failed);
        assert_eq!(outcome.reason.as_deref(), Some("fuel"));
        assert_eq!(outcome.outputs[0].size, 12);
        assert_eq!(outcome.outputs[0].id.id(), "ab".repeat(32));
        assert_eq!(outcome.usage.fuel, 99);
    }
}
