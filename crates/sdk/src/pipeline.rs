//! Runs of a linked pipeline app's pipelines: start one, read it, cancel it. The calls are
//! untyped by the pipeline; a typed client wraps them.
//! Spec: <https://calimero-network.github.io/core/protocol/compute-actions/#runs-an-app-starts>

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Value};

use crate::error::Result;
use crate::xcall::{decode, Pending};

/// What a new run is given.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    /// Per input of the pipeline, ids of files the pipeline app holds.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Vec<String>>,
    /// Per param of the pipeline, its value.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Value>,
    /// The most all the run's jobs may use together. A start without it is refused
    /// `MAX_USAGE_REQUIRED`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_usage: Option<Usage>,
    /// Starts with this app's same key are one run. Without it, only a re-run of the calling
    /// method answers the run it already started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// An amount of fuel and wall time, serialized as decimal strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub fuel: u64,
    /// The total of the jobs' own wall time, in milliseconds.
    pub wall_ms: u64,
}

impl Serialize for Usage {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        json!({ "fuel": self.fuel.to_string(), "wallMs": self.wall_ms.to_string() }).serialize(s)
    }
}

/// A started run.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    /// The run's id.
    pub run: String,
    /// Under a usage budget, the most the pipeline could use at its caps, as decimal strings.
    pub worst_case: Option<WorstCase>,
}

/// What a pipeline could use at its caps, as decimal strings.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorstCase {
    pub fuel: String,
    pub wall_ms: String,
}

/// Starts a run of `pipeline` on the linked pipeline app `app`. Calls, timers and actions.
pub fn start(app: &str, pipeline: &str, start: &Start) -> Pending<Result<Started>> {
    let args = json!({ "pipeline": pipeline, "start": start });
    Pending::call(app, "pipeline.start", &args, decode::<Started>)
}

/// The run `run` this app started on `app`, as the pipeline run routes show it: `state`,
/// `steps` and so on. Calls, timers, views and actions.
pub fn get(app: &str, run: &str) -> Pending<Result<Value>> {
    Pending::view(app, "pipeline.get", &json!({ "run": run }), decode::<Value>)
}

/// Cancels the run `run` this app started on `app`. Calls, timers and actions.
pub fn cancel(app: &str, run: &str) -> Pending<Result<()>> {
    Pending::call(app, "pipeline.cancel", &json!({ "run": run }), decode::<()>)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::env::mock;
    use crate::xcall::{block_on, Kind, Request};

    #[test]
    fn each_call_names_the_nodes_method_and_arguments() {
        mock::reset();
        mock::with_mut(|s| {
            s.sync_xcalls = Some(Arc::new(|r: &Request| {
                let answer = match r.method.as_str() {
                    "pipeline.start" => {
                        json!({ "run": "r1", "worstCase": { "fuel": "7", "wallMs": "8" } })
                    }
                    "pipeline.get" => json!({ "state": "running" }),
                    _ => json!(null),
                };
                Ok(answer.to_string().into_bytes())
            }));
        });
        let full = Start {
            inputs: [("docs".to_owned(), vec!["f1".to_owned()])].into(),
            params: [("min-len".to_owned(), json!(4))].into(),
            max_usage: Some(Usage {
                fuel: u64::MAX,
                wall_ms: 5_000,
            }),
            idempotency_key: Some("k".to_owned()),
        };
        let started = block_on(start("jobs", "count", &full)).unwrap();
        let worst = started.worst_case.unwrap();
        assert_eq!(
            (
                started.run.as_str(),
                worst.fuel.as_str(),
                worst.wall_ms.as_str()
            ),
            ("r1", "7", "8")
        );
        let _bare = block_on(start("jobs", "count", &Start::default())).unwrap();
        assert_eq!(block_on(get("jobs", "r1")).unwrap()["state"], "running");
        block_on(cancel("jobs", "r1")).unwrap();

        let sent: Vec<(Kind, String, String, serde_json::Value)> = mock::with_mut(|s| {
            s.sync_batches
                .iter()
                .flatten()
                .map(|r| {
                    let args = serde_json::from_slice(&r.args).unwrap();
                    (r.kind, r.app.clone(), r.method.clone(), args)
                })
                .collect()
        });
        let want = |kind, method: &str, args| (kind, "jobs".to_owned(), method.to_owned(), args);
        assert_eq!(
            sent,
            [
                want(
                    Kind::Call,
                    "pipeline.start",
                    json!({ "pipeline": "count", "start": {
                        "inputs": { "docs": ["f1"] }, "params": { "min-len": 4 },
                        "maxUsage": { "fuel": "18446744073709551615", "wallMs": "5000" },
                        "idempotencyKey": "k" } })
                ),
                want(
                    Kind::Call,
                    "pipeline.start",
                    json!({ "pipeline": "count", "start": {} })
                ),
                want(Kind::View, "pipeline.get", json!({ "run": "r1" })),
                want(Kind::Call, "pipeline.cancel", json!({ "run": "r1" })),
            ]
        );
    }
}
