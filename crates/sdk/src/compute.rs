//! Compute runs: what a `#[app::compute]` method sees of its run (its id, the files it may read
//! and a way to report progress), and how a call, timer or init starts and cancels runs and
//! publishes a done run's output. Outside a compute run there is no run and no input; `start`,
//! `cancel` and `publish` work only in a logged write.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::blob::BlobRef;
use crate::error::{AppError, Result};
use crate::AbiType;

#[cfg(not(target_arch = "wasm32"))]
const NOT_A_RUN_OUTPUT: &str = "NOT_A_RUN_OUTPUT"; // what the host answers for an id that is no done run's output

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
// world lacks is a stub: a trap for `start`, `cancel` and `publish`, never emitted as an import.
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

    pub fn publish(_id: &str) -> Result<String, String> {
        core::arch::wasm32::unreachable()
    }

    pub fn uploader(_id: &str) -> Option<String> {
        core::arch::wasm32::unreachable()
    }

    pub fn grant_export(_id: &str, _ttl_secs: u32) -> Result<String, String> {
        core::arch::wasm32::unreachable()
    }

    pub fn request_public(_id: &str) -> Result<(), String> {
        core::arch::wasm32::unreachable()
    }

    pub fn make_private(_id: &str) -> Result<(), String> {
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

    pub fn publish(id: &str) -> Result<String, String> {
        runs::publish(id)
    }

    pub fn uploader(id: &str) -> Option<String> {
        runs::uploader(id)
    }

    pub fn grant_export(id: &str, ttl_secs: u32) -> Result<String, String> {
        runs::grant_export(id, ttl_secs)
    }

    pub fn request_public(id: &str) -> Result<(), String> {
        runs::request_public(id)
    }

    pub fn make_private(id: &str) -> Result<(), String> {
        runs::make_private(id)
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

    pub fn publish(_id: &str) -> Result<String, String> {
        Err(super::NOT_A_RUN_OUTPUT.to_owned())
    }

    pub fn uploader(_id: &str) -> Option<String> {
        None
    }

    pub fn grant_export(_id: &str, _ttl_secs: u32) -> Result<String, String> {
        Err("export grants need a node".to_owned())
    }

    pub fn request_public(_id: &str) -> Result<(), String> {
        Err("public files need a node".to_owned())
    }

    pub fn make_private(_id: &str) -> Result<(), String> {
        Err("public files need a node".to_owned())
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

/// Asks for an active run to end: its result method then receives a cancelled outcome.
pub fn cancel(run: &RunId) -> Result<()> {
    backend::cancel(run.as_str()).map_err(fail)
}

/// The account that uploaded the sealed file `id`, fixed at its upload; none for a file a call
/// or a run made, and for an id the app does not hold. Not callable in a compute run.
pub(crate) fn uploader(id: &BlobRef) -> Option<String> {
    backend::uploader(&id.id())
}

pub(crate) fn grant_export(id: &BlobRef, ttl_secs: u32) -> std::result::Result<String, String> {
    backend::grant_export(&id.id(), ttl_secs)
}

pub(crate) fn request_public(id: &BlobRef) -> std::result::Result<(), String> {
    backend::request_public(&id.id())
}

pub(crate) fn make_private(id: &BlobRef) -> std::result::Result<(), String> {
    backend::make_private(&id.id())
}

/// Turns the output of one of this app's done compute runs into a plain blob, which downloads
/// only through a `blobs.grant` made in a logged write. Anything else answers `NOT_A_RUN_OUTPUT`.
pub fn publish(output: &BlobRef) -> Result<BlobRef> {
    let id = backend::publish(&output.id()).map_err(fail)?;
    BlobRef::parse(&id).ok_or_else(|| fail(format!("the host returned a malformed blob id: {id}")))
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
/// failure as the run's record does; `result` is the method's return as base64, set only when done.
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
