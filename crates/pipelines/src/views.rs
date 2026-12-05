//! What the library serves: a run's structure, status, counts and usage, a page of runs, and an
//! estimate in units. Files, results and ids are the node's to serve, to its readers.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::host::{Host, Units};
use crate::rows::{Head, StepRow};
use crate::wave::SELF_MODULE;
use crate::{PipelineError, Pipelines};

pub const DEFAULT_RUNS_PAGE: usize = 20; // runs a page answers when the caller names no limit
pub const MAX_RUNS_PAGE: usize = 100; // the most runs a page answers

/// Fuel and wall time as strings: a sum of many runs passes what a JSON number holds exactly.
fn units_json(u: Units) -> Value {
    json!({ "fuel": u.fuel.to_string(), "wallMs": u.wall_ms.to_string() })
}

/// A run's head as a page lists it.
fn summary(h: &Head) -> Value {
    json!({
        "id": h.id,
        "pipeline": h.pipeline,
        "hash": h.hash,
        "caller": h.caller,
        "state": h.state,
        "startTsMs": h.start_ts_ms,
        "endTsMs": h.end_ts_ms,
        "cancelRequested": h.cancel_requested,
        "failFast": h.fail_fast,
        "stopping": h.stopping,
        "retryOf": h.retry_of,
        "usage": units_json(h.usage),
        "maxUsage": h.max_usage.map(units_json),
    })
}

fn step_json(s: &StepRow) -> Value {
    json!({
        "status": s.status,
        "reason": s.reason,
        "fan": { "total": s.fan.total, "items": s.fan.items, "batch": s.fan.batch, "allowed": s.fan.allowed },
        "started": s.started,
        "finished": s.finished,
        "failedItems": s.failed_items,
        "cached": s.cached_count,
        "cachedItems": s.cached_items,
        "capped": s.capped,
        "usage": units_json(s.usage),
    })
}

impl Pipelines {
    /// Runs, fuel and wall time a run of the release's pipeline `name` takes at most, for `counts`
    /// files per input (a missing count takes the step's `maxItems`).
    pub fn estimate(
        &self,
        host: &impl Host,
        name: &str,
        counts: &BTreeMap<String, u32>,
    ) -> Result<Value, PipelineError> {
        let (p, _, _) = self.definition(host, name)?;
        let env = self.env(host, &p);
        let fuel = calimero_pipeline::estimate(&p, &env, counts, None);
        let mut steps = serde_json::Map::new();
        let mut wall_ms: u128 = 0;
        for (step_name, e) in &fuel.steps {
            let step = &p.steps[step_name];
            let module = step
                .module
                .as_deref()
                .or(p.module.as_deref())
                .unwrap_or(SELF_MODULE);
            let cap = env.modules.get(module).and_then(|m| m.get(&step.method));
            let secs = step
                .limits
                .and_then(|l| l.wall_secs)
                .into_iter()
                .chain(cap.map(|c| c.wall_secs))
                .min();
            let wall = e.runs.saturating_mul(u128::from(secs.unwrap_or(0)) * 1000);
            wall_ms = wall_ms.saturating_add(wall);
            let shown = json!({ "runs": e.runs.to_string(), "fuel": e.fuel.to_string(), "wallMs": wall.to_string() });
            let _prev = steps.insert(step_name.clone(), shown);
        }
        Ok(json!({ "steps": steps, "fuel": fuel.fuel.to_string(), "wallMs": wall_ms.to_string() }))
    }

    /// A run as its record has it; `None` for a run this app does not keep.
    pub fn run(&self, host: &impl Host, id: &str) -> Result<Option<Value>, PipelineError> {
        let Some(run) = self.load(host, id)? else {
            return Ok(None);
        };
        let mut v = summary(&run.head);
        let params: BTreeMap<String, Value> = self
            .params(host, id)?
            .into_iter()
            .map(|(name, json)| {
                let shown = if run.head.secret_params.contains(&name) {
                    json!({ "secret": true })
                } else {
                    serde_json::from_str(&json).unwrap_or(Value::Null)
                };
                (name, shown)
            })
            .collect();
        let inputs: BTreeMap<&String, u32> = run
            .head
            .inputs
            .iter()
            .map(|(name, span)| (name, span.count))
            .collect();
        let steps: BTreeMap<&String, Value> = run
            .steps
            .iter()
            .map(|(name, row)| (name, step_json(row)))
            .collect();
        v["params"] = json!(params);
        v["inputs"] = json!(inputs);
        v["limits"] = json!(run.head.limits);
        v["secretParams"] = json!(run.head.secret_params);
        v["finalSteps"] = json!(run.head.final_steps);
        v["steps"] = json!(steps);
        Ok(Some(v))
    }

    /// Runs newest first, at most `limit` (1 to `MAX_RUNS_PAGE`), started before run `before`.
    pub fn runs(
        &self,
        host: &impl Host,
        limit: Option<usize>,
        before: Option<&str>,
    ) -> Result<Value, PipelineError> {
        let meta = self.meta(host)?;
        let mut heads = Vec::new();
        for id in meta.finished.iter().chain(&meta.active) {
            heads.extend(self.head(host, id)?);
        }
        heads.sort_by(|a, b| (b.start_ts_ms, &b.id).cmp(&(a.start_ts_ms, &a.id)));
        let from = match before {
            None => 0,
            Some(id) => heads
                .iter()
                .position(|h| h.id == id)
                .map_or(heads.len(), |i| i + 1),
        };
        let limit = limit.unwrap_or(DEFAULT_RUNS_PAGE).clamp(1, MAX_RUNS_PAGE);
        let page: Vec<Value> = heads.iter().skip(from).take(limit).map(summary).collect();
        Ok(json!({ "runs": page }))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::host::{ItemState, Units};
    use crate::testkit::{Sim, CAPS, USED};
    use crate::StartRequest;

    const SRC: &str = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: docs\ninputs:\n  files: { kind: files, maxItems: 10 }\nparams:\n  lang: { type: string, default: en }\n  token: { type: string, secret: true }\nsteps:\n  each: { method: m, forEach: inputs.files, maxItems: 10, batch: 2, limits: { wallSecs: 4 } }\n  all: { method: m, collect: each.outputs }\noutputs: [all.outputs]\n";

    fn started(sim: &mut Sim, files: usize) -> String {
        sim.publish(SRC);
        let req = StartRequest {
            pipeline: "docs".into(),
            inputs: BTreeMap::from([(
                "files".to_owned(),
                (0..files).map(|i| format!("f{i}")).collect(),
            )]),
            params: BTreeMap::from([("token".to_owned(), json!("s3cret"))]),
            max_usage: Some(Units {
                fuel: 50_000,
                wall_ms: 600_000,
            }),
            ..StartRequest::default()
        };
        sim.launch("alice", &req).unwrap().run
    }

    #[test]
    fn a_run_shows_structure_status_counts_and_usage_only() {
        let mut sim = Sim::new();
        sim.host.now_ms = 1_000;
        let run = started(&mut sim, 3);
        let _i = sim.finish(&run, "each", 0, ItemState::Done);
        let _i = sim.finish(&run, "each", 1, ItemState::Failed);
        sim.deliver_all();
        let v = sim.lib.run(&sim.host, &run).unwrap().unwrap();
        assert_eq!(v["id"], run.as_str());
        assert_eq!(v["pipeline"], "docs");
        assert_eq!(v["caller"], "alice");
        assert_eq!(v["state"], "failed");
        assert_eq!(v["startTsMs"], 1_000);
        assert_eq!(v["inputs"], json!({ "files": 3 }));
        assert_eq!(
            v["params"],
            json!({ "lang": "en", "token": { "secret": true } })
        );
        assert_eq!(v["secretParams"], json!(["token"]));
        assert_eq!(v["finalSteps"], json!(["all"]));
        assert_eq!(
            v["maxUsage"],
            json!({ "fuel": "50000", "wallMs": "600000" })
        );
        assert_eq!(v["usage"]["fuel"], (2 * USED.fuel).to_string());
        let each = &v["steps"]["each"];
        assert_eq!(each["status"], "failed");
        assert_eq!(
            each["fan"],
            json!({ "total": 2, "items": 3, "batch": 2, "allowed": 0 })
        );
        assert_eq!(
            (each["started"].clone(), each["finished"].clone()),
            (json!(2), json!(2))
        );
        assert_eq!(each["failedItems"], 1);
        assert_eq!(v["steps"]["all"]["status"], "upstreamFailed");
        let text = v.to_string();
        assert!(!text.contains("s3cret") && !text.contains("f0"), "{text}");
    }

    #[test]
    fn an_unknown_run_is_none() {
        let sim = Sim::new();
        assert_eq!(sim.lib.run(&sim.host, "nope").unwrap(), None);
    }

    #[test]
    fn runs_come_newest_first_in_pages() {
        let mut sim = Sim::new();
        let mut ids = Vec::new();
        for t in 0..5 {
            sim.host.now_ms = t;
            let run = started(&mut sim, 1);
            if t < 2 {
                sim.finish_all(&run);
                sim.finish_all(&run);
            }
            ids.push(run);
        }
        let page = |limit, before: Option<&str>| {
            let v = sim.lib.runs(&sim.host, limit, before).unwrap();
            v["runs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let newest: Vec<_> = ids.iter().rev().cloned().collect();
        assert_eq!(page(None, None), newest);
        assert_eq!(page(Some(2), None), newest[..2]);
        assert_eq!(
            page(Some(2), Some(&ids[2])),
            [ids[1].clone(), ids[0].clone()]
        );
        assert_eq!(page(Some(0), None).len(), 1);
        let v = sim.lib.runs(&sim.host, None, None).unwrap();
        assert!(v["runs"][0].get("steps").is_none());
        assert_eq!(page(Some(500), Some("nope")), Vec::<String>::new());
    }

    #[test]
    fn an_estimate_is_in_units_at_the_lowered_caps() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let counts = BTreeMap::from([("files".to_owned(), 5)]);
        let v = sim.lib.estimate(&sim.host, "docs", &counts).unwrap();
        let fuel = |n: u64| (n * CAPS.fuel).to_string();
        assert_eq!(
            v["steps"]["each"],
            json!({ "runs": "3", "fuel": fuel(3), "wallMs": "12000" })
        );
        let wall = u64::from(CAPS.wall_secs) * 1000;
        assert_eq!(
            v["steps"]["all"],
            json!({ "runs": "1", "fuel": fuel(1), "wallMs": wall.to_string() })
        );
        assert_eq!(v["fuel"], fuel(4));
        assert_eq!(v["wallMs"], (12_000 + wall).to_string());
        assert!(v.get("cost").is_none());
        let worst = sim
            .lib
            .estimate(&sim.host, "docs", &BTreeMap::new())
            .unwrap();
        assert_eq!(worst["steps"]["each"]["runs"], "5");
        let missing = sim.lib.estimate(&sim.host, "nope", &counts).unwrap_err();
        assert_eq!(missing.code, "NO_SUCH_PIPELINE");
    }
}
