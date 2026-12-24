//! Compute runs in the harness: the runs a logged call starts, handed out to the test, and their
//! outcomes delivered to the app's `#[app::compute_result]` method as a node's final delivers them
//! ([One run's life](https://calimero-network.github.io/core/protocol/compute-actions/#one-runs-life)).
//!
//! The harness places no run on a job node: the test decides how each run ends.

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use calimero_app_host::{
    ActiveRun, Caller as HostCaller, InvocationKind, JobStatus, MethodKind, OpenJobs, Runs,
    StartedRun,
};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use super::{Failure, TestApp};
use crate::blob::BlobRef;

/// A compute run a logged call started, as `TestApp::take_compute_starts` hands it out.
#[derive(Clone, Debug, PartialEq)]
pub struct StartedCompute {
    /// The run's id, as `compute::start` answered it.
    pub run: String,
    /// The compute method.
    pub method: String,
    /// Its JSON arguments (`null` when the call sent none).
    pub args: Value,
    /// Its input files, in the order the call named them.
    pub inputs: Vec<BlobRef>,
}

/// How a run ends, for `TestApp::deliver_compute`.
#[derive(Clone, Debug, PartialEq)]
pub enum ComputeEnd {
    /// The compute method returned `result` and wrote `outputs`, in the order it finished them.
    Done {
        result: Value,
        outputs: Vec<Vec<u8>>,
    },
    /// The run failed; `reason` is as the node names it (`fuel`, `memory`, `trap`,
    /// `app-error`, `lost`, `timeout`, `not-granted`, ..).
    Failed { reason: String },
    /// The run was cancelled.
    Cancelled,
}

/// The runs started and not yet ended, and what the test has not taken yet.
#[derive(Default)]
pub(super) struct HarnessRuns {
    /// Each active run, and whether a cancel was asked for it.
    active: Vec<(StartedRun, bool)>,
    started: Vec<StartedRun>,
    cancels: Vec<String>,
}

impl HarnessRuns {
    /// The active runs as one invocation's host sees them.
    pub(super) fn provider(&self) -> Arc<dyn Runs> {
        let active = self
            .active
            .iter()
            .map(|(run, cancel)| ActiveRun {
                cancel_requested: *cancel,
                ..run.to_active()
            })
            .collect();
        Arc::new(Active(active))
    }

    /// What an applied call started and cancelled.
    pub(super) fn record(&mut self, starts: &[StartedRun], cancels: &[String]) {
        for run in starts {
            self.active.push((run.clone(), false));
            self.started.push(run.clone());
        }
        for id in cancels {
            if let Some((_, cancel)) = self.active.iter_mut().find(|(r, _)| &r.run == id) {
                *cancel = true;
            }
            self.cancels.push(id.clone());
        }
    }
}

struct Active(Vec<ActiveRun>);

impl Runs for Active {
    fn active(&self) -> Result<Vec<ActiveRun>, String> {
        Ok(self.0.clone())
    }

    fn open_jobs(&self, _caller: &HostCaller) -> Result<OpenJobs, String> {
        Ok(OpenJobs::default())
    }

    fn job(&self, _id: &str) -> Result<Option<JobStatus>, String> {
        Ok(None)
    }
}

impl TestApp {
    /// The compute runs applied calls started and the harness has not handed out yet, oldest
    /// first. A run stays active until `deliver_compute` ends it.
    ///
    /// # Panics
    ///
    /// Never in practice: the host keeps only JSON arguments and app file ids.
    pub fn take_compute_starts(&mut self) -> Vec<StartedCompute> {
        std::mem::take(&mut self.runs.started)
            .into_iter()
            .map(|r| StartedCompute {
                args: if r.args.is_empty() {
                    Value::Null
                } else {
                    // SAFETY: `compute::start` serializes its arguments as JSON.
                    serde_json::from_slice(&r.args).expect("run arguments are JSON")
                },
                inputs: r
                    .inputs
                    .iter()
                    // SAFETY: an input is a file of the app, whose id is a blob id.
                    .map(|i| BlobRef::parse(&i.id).expect("an input is a blob id"))
                    .collect(),
                run: r.run,
                method: r.method,
            })
            .collect()
    }

    /// The runs applied calls asked to cancel (`compute::cancel`), oldest first. A cancel ends
    /// nothing by itself: deliver `ComputeEnd::Cancelled` as the node would once the job node
    /// stopped.
    pub fn take_compute_cancels(&mut self) -> Vec<String> {
        std::mem::take(&mut self.runs.cancels)
    }

    /// The ids of the runs started and not ended yet, oldest first.
    #[must_use]
    pub fn active_compute_runs(&self) -> Vec<String> {
        self.runs
            .active
            .iter()
            .map(|(r, _)| r.run.clone())
            .collect()
    }

    /// Ends run `run` as `end` says and runs its method's `#[app::compute_result]` method, as a
    /// node's final does: a call as `System`, at the current time, with the outcome
    /// (`ComputeOutcome`) as its one argument. A done run's outputs become files of the app
    /// first, so the result method keeps one by storing its `BlobRef`. The run ends whatever the
    /// result method answers. Not modelled: attempts, usage (reported as zero) and the
    /// `origins-closed` withholding.
    ///
    /// # Errors
    ///
    /// `Refused { 404, "UNKNOWN_RUN" }` for a run that is not active, else the result method's
    /// `Failure`.
    pub fn deliver_compute(&mut self, run: &str, end: ComputeEnd) -> Result<Value, Failure> {
        let Some(at) = self.runs.active.iter().position(|(r, _)| r.run == run) else {
            return Err(Failure::Refused {
                status: 404,
                code: "UNKNOWN_RUN".to_owned(),
            });
        };
        let (started, _) = self.runs.active.remove(at);
        let result_method = match self.prepared.abi.methods.get(&started.method) {
            Some(m) => match &m.kind {
                MethodKind::Compute(caps) => caps.result.clone(),
                _ => String::new(),
            },
            None => String::new(),
        };
        let (status, reason, result, outputs) = match end {
            ComputeEnd::Done { result, outputs } => {
                let outputs: Vec<Value> = outputs
                    .iter()
                    .map(|bytes| {
                        json!({
                            "id": self.files.insert(bytes),
                            "size": bytes.len().to_string(),
                            "sha256": hex::encode(Sha256::digest(bytes)),
                        })
                    })
                    .collect();
                // SAFETY: a JSON value always serializes.
                let bytes = serde_json::to_vec(&result).expect("a JSON value serializes");
                ("done", Value::Null, json!(STANDARD.encode(bytes)), outputs)
            }
            ComputeEnd::Failed { reason } => ("failed", json!(reason), Value::Null, Vec::new()),
            ComputeEnd::Cancelled => ("cancelled", Value::Null, Value::Null, Vec::new()),
        };
        if result_method.is_empty() {
            return Ok(Value::Null);
        }
        let outcome = json!({
            "run": started.run,
            "method": started.method,
            "attempt": 1,
            "status": status,
            "reason": reason,
            "result": result,
            "outputs": outputs,
            "usage": { "cpuSeconds": 0.0, "gibSeconds": 0.0, "fuel": "0" },
        });
        // SAFETY: a JSON value always serializes.
        let args = serde_json::to_vec(&outcome).expect("a JSON value serializes");
        self.run_with(
            InvocationKind::Call,
            HostCaller::System,
            None,
            &result_method,
            args,
            None,
        )
    }
}
