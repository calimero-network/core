//! App events a decision emits when it moves a run: metadata only, never a result or a file id.
//! A subscriber treats each as "refetch now"; at most one per step per decision.

use serde_json::json;

use crate::host::Host;
use crate::machine::Run;
use crate::rows::{RowError, RunState, StepRow, StepStatus};

pub const RUN_EVENT: &str = "pipelineRun"; // the run started, was asked to cancel, or changed state
pub const STEP_EVENT: &str = "pipelineStep"; // a step's status or counters moved
pub const END_EVENT: &str = "pipelineEnd"; // the run ended

/// The events of what `run` changed since it was loaded.
pub(crate) fn emit(host: &mut impl Host, run: &Run) -> Result<(), RowError> {
    let (old, old_steps) = &run.loaded;
    let h = &run.head;
    let new = old.id != h.id;
    if new || old.state != h.state || old.cancel_requested != h.cancel_requested {
        let data = json!({
            "run": h.id,
            "state": h.state,
            "startTsMs": h.start_ts_ms,
            "endTsMs": h.end_ts_ms,
            "cancelRequested": h.cancel_requested,
        });
        host.emit(RUN_EVENT, &data)?;
    }
    for (name, s) in &run.steps {
        let shown = |r: &StepRow| (r.status, r.finished, r.failed_items, r.cached_items);
        let moved = match old_steps.get(name) {
            Some(was) => shown(was) != shown(s),
            None => s.status != StepStatus::Pending,
        };
        if moved {
            let data = json!({
                "run": h.id,
                "step": name,
                "status": s.status,
                "finished": s.finished,
                "total": s.fan.total,
                "failedItems": s.failed_items,
                "cachedItems": s.cached_items,
            });
            host.emit(STEP_EVENT, &data)?;
        }
    }
    if h.state != RunState::Running && (new || old.state == RunState::Running) {
        host.emit(END_EVENT, &json!({ "run": h.id, "state": h.state }))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::ItemState;
    use crate::testkit::Sim;

    const HEAD: &str = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: p\n";

    fn kinds(sim: &Sim) -> Vec<String> {
        sim.host
            .events
            .iter()
            .map(|(kind, data)| match kind.as_str() {
                STEP_EVENT => format!(
                    "{}:{}",
                    data["step"].as_str().unwrap(),
                    data["status"].as_str().unwrap()
                ),
                _ => format!("{kind}:{}", data["state"].as_str().unwrap()),
            })
            .collect()
    }

    #[test]
    fn a_subscriber_sees_every_step_move_and_the_end() {
        let mut sim = Sim::new();
        let src = format!("{HEAD}steps:\n  a: {{ method: m }}\n  b: {{ method: m, needs: [a] }}\n");
        let run = sim.open(&src, &[], &[]).unwrap();
        sim.finish_all(&run);
        sim.finish_all(&run);
        assert_eq!(
            kinds(&sim),
            [
                "pipelineRun:running",
                "a:running",
                "a:succeeded",
                "b:running",
                "pipelineRun:succeeded",
                "b:succeeded",
                "pipelineEnd:succeeded",
            ]
        );
        let (_, end) = sim.host.events.last().unwrap();
        assert_eq!(end["run"], run.as_str());
    }

    #[test]
    fn a_step_event_carries_its_counters() {
        let mut sim = Sim::new();
        let src = format!("{HEAD}inputs:\n  docs: {{ kind: files }}\nsteps:\n  each: {{ method: m, forEach: inputs.docs, maxItems: 9, allowFailures: 1 }}\n");
        let run = sim.open(&src, &[("docs", 3)], &[]).unwrap();
        let _i = sim.finish(&run, "each", 0, ItemState::Failed);
        sim.deliver_all();
        let (kind, data) = sim.host.events.last().unwrap();
        assert_eq!(kind, STEP_EVENT);
        let want = json!({ "run": run, "step": "each", "status": "running", "finished": 1, "total": 3, "failedItems": 1, "cachedItems": 0 });
        assert_eq!(*data, want);
    }

    #[test]
    fn a_decision_emits_one_event_per_step_however_many_finals_it_records() {
        let mut sim = Sim::new();
        let src = format!("{HEAD}inputs:\n  docs: {{ kind: files }}\nsteps:\n  each: {{ method: m, forEach: inputs.docs, maxItems: 9 }}\n  after: {{ method: m, needs: [each] }}\n");
        let run = sim.open(&src, &[("docs", 3)], &[]).unwrap();
        for i in 0..3 {
            let _i = sim.finish(&run, "each", i, ItemState::Done);
            sim.lose();
        }
        sim.host.events.clear();
        sim.tick().unwrap();
        assert_eq!(kinds(&sim), ["after:running", "each:succeeded"]);
        sim.host.events.clear();
        sim.tick().unwrap();
        assert!(sim.host.events.is_empty());
    }

    #[test]
    fn events_never_carry_results_or_file_ids() {
        let mut sim = Sim::new();
        let src = format!("{HEAD}inputs:\n  docs: {{ kind: files }}\nparams:\n  token: {{ type: string, secret: true }}\nsteps:\n  each: {{ method: m, forEach: inputs.docs, maxItems: 9, args: {{ t: params.token }} }}\n");
        let run = sim
            .open(&src, &[("docs", 2)], &[("token", json!("s3cret"))])
            .unwrap();
        sim.finish_all(&run);
        let text = format!("{:?}", sim.host.events);
        assert!(text.contains("pipelineEnd"));
        for secret in ["s3cret", "docs0", "docs1"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }

    #[test]
    fn a_cancel_is_a_run_event() {
        let mut sim = Sim::new();
        let src = format!("{HEAD}steps:\n  a: {{ method: m }}\n");
        let run = sim.open(&src, &[], &[]).unwrap();
        sim.host.events.clear();
        sim.decide(|lib, host| lib.cancel(host, &run)).unwrap();
        let (kind, data) = &sim.host.events[0];
        assert_eq!(
            (kind.as_str(), data["cancelRequested"].clone()),
            (RUN_EVENT, json!(true))
        );
    }
}
