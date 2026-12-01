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
    /// The most the run may cost, in micro-units. A start without it is refused
    /// `MAX_COST_REQUIRED`.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "decimal_string"
    )]
    pub max_cost: Option<u64>,
    /// Starts with this app's same key are one run. Without it, only a re-run of the calling
    /// method answers the run it already started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// A started run.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Started {
    /// The run's id.
    pub run: String,
    /// Under a cost cap, the most the run could cost, in micro-units as a decimal string.
    pub worst_case: Option<String>,
}

fn decimal_string<S: Serializer>(n: &Option<u64>, s: S) -> std::result::Result<S::Ok, S::Error> {
    n.map(|n| n.to_string()).serialize(s)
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
                    "pipeline.start" => json!({ "run": "r1", "worstCase": "7" }),
                    "pipeline.get" => json!({ "state": "running" }),
                    _ => json!(null),
                };
                Ok(answer.to_string().into_bytes())
            }));
        });
        let full = Start {
            inputs: [("docs".to_owned(), vec!["f1".to_owned()])].into(),
            params: [("min-len".to_owned(), json!(4))].into(),
            max_cost: Some(u64::MAX),
            idempotency_key: Some("k".to_owned()),
        };
        let started = block_on(start("jobs", "count", &full)).unwrap();
        assert_eq!(
            (started.run.as_str(), started.worst_case.as_deref()),
            ("r1", Some("7"))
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
                        "maxCost": "18446744073709551615", "idempotencyKey": "k" } })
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
