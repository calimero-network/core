//! Cancel and retry, the two calls that act on a run after its start.

use std::collections::BTreeMap;

use calimero_pipeline::{from_canonical, Limits, Pipeline};

use crate::host::{Host, Units};
use crate::machine::NewRun;
use crate::rows::RunState;
use crate::start::{RunStarted, MAX_ACTIVE_PIPELINE_RUNS};
use crate::wave::{Decision, SELF_MODULE};
use crate::{PipelineError, Pipelines};

/// A retry: the run to repeat, step limits that replace its own, and its budget.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetryRequest {
    pub run: String,
    pub limits: BTreeMap<String, Limits>,
    pub max_usage: Option<Units>,
}

/// Limits of a retry: only steps of the pipeline, each field above zero and within the method's
/// caps.
fn check_limits(
    host: &impl Host,
    p: &Pipeline,
    limits: &BTreeMap<String, Limits>,
) -> Result<(), PipelineError> {
    let bad = |why: String| PipelineError::new("BAD_LIMITS", why);
    for (name, l) in limits {
        let step = p
            .steps
            .get(name)
            .ok_or_else(|| bad(format!("`{name}` is not a step of the pipeline")))?;
        let module = step.module.as_deref().or(p.module.as_deref());
        let cap = host
            .methods(module.filter(|m| *m != SELF_MODULE))
            .and_then(|methods| methods.get(&step.method).copied())
            .ok_or_else(|| bad(format!("step `{name}` runs a method the release lacks")))?;
        let given = [
            (l.fuel, cap.fuel),
            (l.memory_mib.map(u64::from), u64::from(cap.memory_mib)),
            (l.wall_secs.map(u64::from), u64::from(cap.wall_secs)),
        ];
        if given.iter().any(|(v, _)| *v == Some(0)) {
            return Err(bad(format!("a limit of step `{name}` is zero")));
        }
        if given.iter().any(|(v, cap)| v.is_some_and(|v| v > *cap)) {
            let why = format!("limits of step `{name}` may only lower the method's caps");
            return Err(PipelineError::new("LIMIT_EXCEEDS_CAP", why));
        }
    }
    Ok(())
}

impl Pipelines {
    /// Cancels a running run: pending steps end cancelled, the group's runs are stopped and end
    /// through their finals.
    pub fn cancel(&self, host: &mut impl Host, run: &str) -> Result<(), PipelineError> {
        let mut meta = self.meta(host)?;
        self.writable(&meta)?;
        let not_running = || PipelineError::new("NOT_RUNNING", "the pipeline run is not running");
        let mut loaded = self.load(host, run)?.ok_or_else(not_running)?;
        if loaded.head.state != RunState::Running {
            return Err(not_running());
        }
        if loaded.head.cancel_requested {
            return Ok(());
        }
        loaded.head.cancel_requested = true;
        host.cancel_group(run).map_err(|r| {
            PipelineError::new(r.code(), "the node refused to cancel the run's group")
        })?;
        self.progress(host, &mut meta, &mut loaded, &mut Decision::call())
    }

    /// Starts a run again from an ended one: its definition, inputs and params, and the compute
    /// its group pinned.
    pub fn retry(
        &self,
        host: &mut impl Host,
        caller: &str,
        req: &RetryRequest,
    ) -> Result<RunStarted, PipelineError> {
        let meta = self.meta(host)?;
        self.writable(&meta)?;
        let old = self
            .head(host, &req.run)?
            .ok_or_else(|| PipelineError::new("NOT_FOUND", "no such pipeline run"))?;
        if old.state == RunState::Running {
            return Err(PipelineError::new(
                "STILL_RUNNING",
                "the pipeline run has not ended",
            ));
        }
        let def = self.def(host, &old.hash)?.ok_or_else(|| {
            PipelineError::new("PIPELINE_UNAVAILABLE", "the run's definition is gone")
        })?;
        let pipeline = from_canonical(def.json.as_bytes()).map_err(|_| {
            PipelineError::new("BAD_PIPELINE", "the run's definition is unreadable")
        })?;
        check_limits(host, &pipeline, &req.limits)?;
        if meta.active.len() >= MAX_ACTIVE_PIPELINE_RUNS {
            let why = "this app has too many pipeline runs going; wait for one to end";
            return Err(PipelineError::new("TOO_MANY_PIPELINE_RUNS", why));
        }
        let params = self
            .params(host, &old.id)?
            .into_iter()
            .map(|(k, v)| Ok((k, serde_json::from_str(&v)?)))
            .collect::<Result<_, serde_json::Error>>()
            .map_err(|_| PipelineError::new("ROW_UNREADABLE", "the run's params are unreadable"))?;
        let run = self.open(
            host,
            NewRun {
                pipeline,
                hash: old.hash,
                json: def.json,
                inputs: self.inputs(host, &old.id)?,
                params,
                caller: caller.to_owned(),
                max_usage: req.max_usage,
                limits: req.limits.clone(),
                retry_of: Some(old.id),
                key: None,
                secret_params: old.secret_params,
            },
        )?;
        Ok(RunStarted { run })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{GroupState, ItemState, Refusal};
    use crate::rows::StepStatus;
    use crate::testkit::{Sim, CAPS};
    use crate::StartRequest;

    const SRC: &str = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: docs\ninputs:\n  files: { kind: files, maxItems: 10 }\nparams:\n  lang: { type: string, default: en }\nsteps:\n  each: { method: m, forEach: inputs.files, maxItems: 10, allowFailures: 0 }\n  after: { method: m, needs: [each] }\n";

    fn started(sim: &mut Sim, files: usize) -> String {
        sim.publish(SRC);
        let req = StartRequest {
            pipeline: "docs".into(),
            inputs: BTreeMap::from([(
                "files".to_owned(),
                (0..files).map(|i| format!("f{i}")).collect(),
            )]),
            params: BTreeMap::from([("lang".to_owned(), serde_json::json!("fr"))]),
            ..StartRequest::default()
        };
        sim.launch("alice", &req).unwrap().run
    }

    fn cancel(sim: &mut Sim, run: &str) -> Result<(), PipelineError> {
        sim.decide(|lib, host| lib.cancel(host, run))
    }

    fn retry(sim: &mut Sim, req: &RetryRequest) -> Result<String, PipelineError> {
        let mut out = String::new();
        sim.decide(|lib, host| {
            out = lib.retry(host, "bob", req)?.run;
            Ok(())
        })?;
        Ok(out)
    }

    fn of(run: &str) -> RetryRequest {
        RetryRequest {
            run: run.into(),
            ..RetryRequest::default()
        }
    }

    #[test]
    fn a_cancel_stops_the_group_and_ends_the_run_cancelled() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 2);
        cancel(&mut sim, &run).unwrap();
        let head = sim.head(&run);
        assert!(head.cancel_requested);
        assert_eq!(sim.step(&run, "after").status, StepStatus::Cancelled);
        assert_eq!(sim.host.groups[&run].state, GroupState::Cancelling);
        assert!(sim.all_flagged(&run));
        sim.host.end_cancelled();
        assert_eq!(
            cancel(&mut sim, &run),
            Ok(()),
            "the node ended the group before the run"
        );
        sim.deliver_all();
        assert_eq!(sim.host.groups[&run].state, GroupState::Ended);
        assert_eq!(sim.head(&run).state, RunState::Cancelled);
        let each = sim.step(&run, "each");
        assert_eq!(
            (each.status, each.reason.as_deref()),
            (StepStatus::Failed, Some("cancelled"))
        );
    }

    #[test]
    fn a_second_cancel_is_ok_and_a_cancel_of_an_ended_or_unknown_run_is_refused() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 1);
        cancel(&mut sim, &run).unwrap();
        cancel(&mut sim, &run).unwrap();
        sim.deliver_all();
        assert_eq!(cancel(&mut sim, &run).unwrap_err().code, "NOT_RUNNING");
        assert_eq!(cancel(&mut sim, "nope").unwrap_err().code, "NOT_RUNNING");
    }

    #[test]
    fn a_cancel_the_node_refuses_changes_nothing() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 1);
        let _gone = sim.host.groups.remove(&run);
        let rows = sim.host.rows.clone();
        assert_eq!(cancel(&mut sim, &run).unwrap_err().code, "NO_SUCH_GROUP");
        assert_eq!(sim.host.rows, rows);
    }

    #[test]
    fn a_retry_repeats_the_run_with_its_inputs_params_and_pin() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 2);
        let _i = sim.finish(&run, "each", 0, ItemState::Failed);
        sim.deliver_all();
        assert_eq!(sim.head(&run).state, RunState::Failed);
        let again = retry(&mut sim, &of(&run)).unwrap();
        let head = sim.head(&again);
        assert_eq!(
            (head.retry_of.as_deref(), head.caller.as_str()),
            (Some(run.as_str()), "bob")
        );
        assert_eq!(head.hash, sim.head(&run).hash);
        let policy = &sim.host.groups[&again].policy;
        assert_eq!(policy.pin_from.as_deref(), Some(run.as_str()));
        assert_eq!(policy.inputs, ["f0", "f1"]);
        assert_eq!(
            sim.lib.params(&sim.host, &again).unwrap()["lang"],
            r#""fr""#
        );
        assert_eq!(sim.step(&again, "each").started, 2);
    }

    #[test]
    fn a_retry_needs_an_ended_run_it_still_keeps() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 1);
        assert_eq!(
            retry(&mut sim, &of(&run)).unwrap_err().code,
            "STILL_RUNNING"
        );
        assert_eq!(retry(&mut sim, &of("nope")).unwrap_err().code, "NOT_FOUND");
    }

    #[test]
    fn a_retry_runs_with_raised_or_lowered_limits_within_the_caps() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 1);
        cancel(&mut sim, &run).unwrap();
        sim.deliver_all();
        let limits = |step: &str, l: Limits| RetryRequest {
            limits: BTreeMap::from([(step.to_owned(), l)]),
            ..of(&run)
        };
        let fuel = |f| Limits {
            fuel: Some(f),
            ..Limits::default()
        };
        let again = retry(&mut sim, &limits("each", fuel(7))).unwrap();
        assert_eq!(sim.spec(&again, "each", 0).limits.unwrap().fuel, 7);
        let over = retry(&mut sim, &limits("each", fuel(CAPS.fuel + 1))).unwrap_err();
        assert_eq!(over.code, "LIMIT_EXCEEDS_CAP");
        for bad in [limits("nope", fuel(1)), limits("each", fuel(0))] {
            assert_eq!(retry(&mut sim, &bad).unwrap_err().code, "BAD_LIMITS");
        }
    }

    #[test]
    fn a_retry_whose_definition_is_gone_is_refused() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 1);
        cancel(&mut sim, &run).unwrap();
        sim.deliver_all();
        let hash = sim.head(&run).hash;
        let _gone = sim.host.rows.remove(format!("p/def/{hash}").as_bytes());
        let refused = retry(&mut sim, &of(&run)).unwrap_err();
        assert_eq!(refused.code, "PIPELINE_UNAVAILABLE");
    }

    #[test]
    fn a_retry_counts_toward_the_active_runs_and_carries_its_budget() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 1);
        cancel(&mut sim, &run).unwrap();
        sim.deliver_all();
        let budget = Units {
            fuel: 9_000,
            wall_ms: 90_000,
        };
        let req = RetryRequest {
            max_usage: Some(budget),
            ..of(&run)
        };
        let again = retry(&mut sim, &req).unwrap();
        assert_eq!(sim.host.groups[&again].policy.max_usage, Some(budget));
        for _ in 1..MAX_ACTIVE_PIPELINE_RUNS {
            let _run = started(&mut sim, 1);
        }
        assert_eq!(
            retry(&mut sim, &of(&run)).unwrap_err().code,
            "TOO_MANY_PIPELINE_RUNS"
        );
    }

    #[test]
    fn a_retry_the_node_refuses_leaves_nothing_behind() {
        let mut sim = Sim::new();
        let run = started(&mut sim, 1);
        cancel(&mut sim, &run).unwrap();
        sim.deliver_all();
        sim.host.refuse_group = Some(Refusal::Other("INPUT_EXPIRED".into()));
        let rows = sim.host.rows.clone();
        assert_eq!(
            retry(&mut sim, &of(&run)).unwrap_err().code,
            "INPUT_EXPIRED"
        );
        assert_eq!(sim.host.rows, rows);
    }
}
