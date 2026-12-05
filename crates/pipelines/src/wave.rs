//! Waves: the runs a step starts in one decision. A fan-out keeps at most `maxParallel` runs going,
//! held further to the queue's room, the budget left and the decision's byte bound. Each of those
//! is a hint the node judges again, so a stale one costs a refused start, never an overspend.
//! Runs name their files and the results they embed by label and position; the library never
//! reads either.

use std::collections::BTreeMap;

use calimero_pipeline::{parse_ref, AllowFailures, Pipeline, Ref, Step};
use serde_json::{Map, Value};

use crate::host::{Caps, Host, Input, Refusal, Source, Splice, StartSpec, Units};
use crate::machine::Run;
use crate::rows::{FanOut, Meta, RowError, StepStatus};
use crate::Pipelines;

pub const DECISION_START_BYTES: usize = 896 * 1024; // encoded starts of one call, under the entry cap
pub const CALLBACK_START_BYTES: usize = 256 * 1024; // the same inside a final, which carries its report
pub const MAX_RUN_INPUTS: u64 = 10_000; // files one run's inputs expand to
pub const MAX_ARGS_BYTES: usize = 64 * 1024; // one run's args as JSON
pub(crate) const COST_CAP: &str = "COST_CAP"; // a step stopped because the budget keeps runs out
pub(crate) const SELF_MODULE: &str = "self"; // a step's name for the release's own compute
const START_BYTES: usize = 128; // a start's fixed fields, encoded
const REF_BYTES: usize = 32; // one input or splice reference, encoded

/// The start bytes one decision may still carry. Its start count needs no bound of its own: the
/// app's active-run slots bound it, and the node refuses a start past its per-call bound.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Decision {
    bytes: usize,
}

impl Decision {
    pub(crate) fn call() -> Self {
        Self {
            bytes: DECISION_START_BYTES,
        }
    }

    pub(crate) fn callback() -> Self {
        Self {
            bytes: CALLBACK_START_BYTES,
        }
    }
}

/// The definition and bound params a run's steps are built from.
pub(crate) struct Plan {
    pub pipeline: Pipeline,
    pub params: BTreeMap<String, Value>,
}

/// What a run's `item` stands for in its args.
enum ItemArg {
    None,
    /// The run's own lead files.
    Files,
    Results(String),
}

/// A step's caps: the method's, lowered by the step's limits and the run's overrides.
fn caps_of(host: &impl Host, plan: &Plan, run: &Run, name: &str) -> Result<Caps, &'static str> {
    let step = plan.pipeline.steps.get(name).ok_or("BAD_REF")?;
    let module = step
        .module
        .as_deref()
        .or(plan.pipeline.module.as_deref())
        .filter(|m| *m != SELF_MODULE);
    let methods = host.methods(module).ok_or("UNKNOWN_MODULE")?;
    let cap = *methods.get(&step.method).ok_or("UNKNOWN_METHOD")?;
    let l = step
        .limits
        .unwrap_or_default()
        .overridden_by(run.head.limits.get(name).copied().unwrap_or_default());
    Ok(Caps {
        fuel: l.fuel.map_or(cap.fuel, |v| v.min(cap.fuel)),
        memory_mib: l
            .memory_mib
            .map_or(cap.memory_mib, |v| v.min(cap.memory_mib)),
        wall_secs: l.wall_secs.map_or(cap.wall_secs, |v| v.min(cap.wall_secs)),
    })
}

/// Items a `forEach` runs over: declared files, an earlier step's outputs or its results.
fn count_of(run: &Run, source: &str) -> Result<u32, &'static str> {
    match parse_ref(source) {
        Some(Ref::Input(n)) => Ok(run.head.inputs.get(n).map_or(0, |s| s.count)),
        Some(Ref::Step(s, "outputs")) => Ok(run.steps.get(s).map_or(0, |r| r.outputs)),
        Some(Ref::Step(s, "results")) => run.steps.get(s).map(|r| r.done).ok_or("BAD_REF"),
        _ => Err("BAD_REF"),
    }
}

/// A ready step's shape: `None` when it has no items, else its fan-out and what one run holds of
/// the budget. A refusal is a stable code that fails the step.
pub(crate) fn shape(
    host: &impl Host,
    plan: &Plan,
    run: &Run,
    name: &str,
) -> Result<Option<(FanOut, Units)>, &'static str> {
    let step = plan.pipeline.steps.get(name).ok_or("BAD_REF")?;
    let caps = caps_of(host, plan, run, name)?;
    let unit = Units {
        fuel: caps.fuel,
        wall_ms: u64::from(caps.wall_secs) * 1000,
    };
    let Some(source) = &step.for_each else {
        return Ok(Some((FanOut::SINGLE, unit)));
    };
    let n = count_of(run, source)?;
    if n == 0 {
        return Ok(None);
    }
    if n > step.max_items.unwrap_or(u32::MAX) {
        return Err("TOO_MANY_ITEMS");
    }
    let batch = step.batch.unwrap_or(1).max(1);
    let allowed = match step.allow_failures {
        None => 0,
        Some(AllowFailures::Count(c)) => c.min(n),
        Some(AllowFailures::Percent(p)) => {
            u32::try_from(u64::from(n) * u64::from(p) / 100).unwrap_or(n)
        }
    };
    let fan = FanOut {
        total: n.div_ceil(batch),
        items: n,
        batch,
        allowed,
    };
    Ok(Some((fan, unit)))
}

/// Files the inputs expand to.
fn expanded(inputs: &[Input]) -> u64 {
    inputs
        .iter()
        .map(|i| match i {
            Input::Declared(_) => 1,
            Input::Outputs { count, .. } => u64::from(*count),
        })
        .sum()
}

/// A run's inputs: the step's `inputs` in the order written, with `lead` where `item` stands, or
/// first when it stands nowhere. Answers where `lead` begins in the expansion.
fn ordered_inputs(
    step: &Step,
    run: &Run,
    lead: &[Input],
) -> Result<(Vec<Input>, u32), &'static str> {
    let placed = step
        .inputs
        .iter()
        .any(|r| matches!(parse_ref(r), Some(Ref::Item)));
    let mut out: Vec<Input> = Vec::new();
    let mut lead_at = None;
    let mut add = |out: &mut Vec<Input>, more: Vec<Input>, is_lead: bool| {
        if is_lead && lead_at.is_none() {
            lead_at = Some(expanded(out));
        }
        for input in more {
            let empty = matches!(input, Input::Outputs { count: 0, .. });
            if !empty && !out.contains(&input) {
                out.push(input);
            }
        }
    };
    if !placed {
        add(&mut out, lead.to_vec(), true);
    }
    for reference in &step.inputs {
        let more = match parse_ref(reference) {
            Some(Ref::Item) => {
                add(&mut out, lead.to_vec(), true);
                continue;
            }
            Some(Ref::Input(n)) => {
                let span = run.head.inputs.get(n).copied().unwrap_or_default();
                (span.from..span.from + span.count)
                    .map(Input::Declared)
                    .collect()
            }
            Some(Ref::Step(s, "outputs")) => vec![Input::Outputs {
                label: s.to_owned(),
                from: 0,
                count: run.steps.get(s).map_or(0, |r| r.outputs),
            }],
            _ => return Err("BAD_REF"),
        };
        add(&mut out, more, false);
    }
    if expanded(&out) > MAX_RUN_INPUTS {
        return Err("TOO_MANY_INPUTS");
    }
    let at = u32::try_from(lead_at.unwrap_or(0)).map_err(|_| "TOO_MANY_INPUTS")?;
    Ok((out, at))
}

/// RFC 6901: `~` and `/` in a key are escaped.
fn pointer_to(base: &str, key: &str) -> String {
    format!("{base}/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// `v` with params filled in; each reference to `item` or a step's results becomes `null` and a
/// splice the node fills.
fn resolve(
    plan: &Plan,
    run: &Run,
    v: &Value,
    pointer: &str,
    item: &Option<(Source, bool)>,
    splices: &mut Vec<Splice>,
) -> Result<Value, &'static str> {
    let mut splice = |source: Source, list: bool| {
        splices.push(Splice {
            pointer: pointer.to_owned(),
            source,
            list,
        });
        Ok(Value::Null)
    };
    match v {
        Value::String(s) => match parse_ref(s) {
            None => Ok(v.clone()),
            Some(Ref::Param(n)) => plan
                .params
                .get(n)
                .cloned()
                .or_else(|| plan.pipeline.params.get(n).and_then(|p| p.default.clone()))
                .ok_or("BAD_REF"),
            Some(Ref::Item) => {
                let (source, list) = item.clone().ok_or("BAD_REF")?;
                splice(source, list)
            }
            Some(Ref::Step(step, "result")) => splice(
                Source::Results {
                    label: step.to_owned(),
                    from: 0,
                    count: 1,
                },
                false,
            ),
            Some(Ref::Step(step, "results")) => {
                let count = run.steps.get(step).map(|r| r.done).ok_or("BAD_REF")?;
                splice(
                    Source::Results {
                        label: step.to_owned(),
                        from: 0,
                        count,
                    },
                    true,
                )
            }
            Some(_) => Err("BAD_REF"),
        },
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, x)| {
                resolve(
                    plan,
                    run,
                    x,
                    &pointer_to(pointer, &i.to_string()),
                    item,
                    splices,
                )
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(map) => map
            .iter()
            .map(|(k, x)| {
                Ok((
                    k.clone(),
                    resolve(plan, run, x, &pointer_to(pointer, k), item, splices)?,
                ))
            })
            .collect::<Result<Map<_, _>, _>>()
            .map(Value::Object),
        _ => Ok(v.clone()),
    }
}

/// A step's args as bytes (none is no bytes), and the splices that fill them.
fn args_of(
    plan: &Plan,
    run: &Run,
    step: &Step,
    item: &Option<(Source, bool)>,
) -> Result<(Vec<u8>, Vec<Splice>), &'static str> {
    let mut splices = Vec::new();
    let mut args = Map::new();
    for (k, v) in &step.args {
        let value = resolve(plan, run, v, &pointer_to("", k), item, &mut splices)?;
        let _prev = args.insert(k.clone(), value);
    }
    if args.is_empty() {
        return Ok((Vec::new(), splices));
    }
    let bytes = serde_json::to_vec(&args).map_err(|_| "BAD_REF")?;
    if bytes.len() > MAX_ARGS_BYTES {
        return Err("ARGS_TOO_LARGE");
    }
    Ok((bytes, splices))
}

/// Run `index` of a running step.
pub(crate) fn build_run(
    plan: &Plan,
    run: &Run,
    name: &str,
    index: u32,
    caps: Caps,
) -> Result<StartSpec, &'static str> {
    let step = plan.pipeline.steps.get(name).ok_or("BAD_REF")?;
    let fan = run.steps.get(name).map(|r| r.fan).unwrap_or(FanOut::SINGLE);
    let (from, count) = (index.saturating_mul(fan.batch), fan.items_of(index));
    let (lead, item) = match step.for_each.as_deref().map(parse_ref) {
        Some(Some(Ref::Input(n))) => {
            let span = run.head.inputs.get(n).copied().unwrap_or_default();
            let lead = (span.from + from..span.from + from + count).map(Input::Declared);
            (lead.collect(), ItemArg::Files)
        }
        Some(Some(Ref::Step(s, "outputs"))) => {
            let lead = Input::Outputs {
                label: s.to_owned(),
                from,
                count,
            };
            (vec![lead], ItemArg::Files)
        }
        Some(Some(Ref::Step(s, "results"))) => (Vec::new(), ItemArg::Results(s.to_owned())),
        Some(_) => return Err("BAD_REF"),
        None => match step.collect.as_deref().and_then(parse_ref) {
            Some(Ref::Step(s, "outputs")) => {
                let total = run.steps.get(s).map_or(0, |r| r.outputs);
                let lead = Input::Outputs {
                    label: s.to_owned(),
                    from: 0,
                    count: total,
                };
                (vec![lead], ItemArg::None)
            }
            _ => (Vec::new(), ItemArg::None),
        },
    };
    let (inputs, lead_at) = ordered_inputs(step, run, &lead)?;
    let item = match item {
        ItemArg::None => None,
        ItemArg::Files => Some((
            Source::Inputs {
                from: lead_at,
                count,
            },
            count != 1,
        )),
        ItemArg::Results(label) => Some((Source::Results { label, from, count }, count != 1)),
    };
    let (args, splices) = args_of(plan, run, step, &item)?;
    let module = step
        .module
        .clone()
        .or_else(|| plan.pipeline.module.clone())
        .filter(|m| m != SELF_MODULE);
    Ok(StartSpec {
        label: name.to_owned(),
        index,
        method: step.method.clone(),
        module,
        args,
        splices,
        inputs,
        limits: Some(caps),
        pool: step.pool.clone(),
        cache: step.cache,
    })
}

/// What a start adds to its decision's entry, a bound rather than an exact size.
fn start_bytes(spec: &StartSpec) -> usize {
    let refs = spec.inputs.len() + spec.splices.len();
    let names = spec.label.len() + spec.method.len() + spec.module.as_ref().map_or(0, String::len);
    let pointers: usize = spec.splices.iter().map(|s| s.pointer.len()).sum();
    START_BYTES + spec.args.len() + names + pointers + refs * REF_BYTES
}

/// Runs the budget left affords at `unit` each; unlimited without a budget.
fn afford(left: Units, unit: Units) -> u32 {
    let by = |left: u64, unit: u64| left.checked_div(unit).unwrap_or(u64::MAX);
    let n = by(left.fuel, unit.fuel).min(by(left.wall_ms, unit.wall_ms));
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl Pipelines {
    /// Fails a running step with `code` and stops its runs still going.
    pub(crate) fn fail_running(&self, host: &mut impl Host, run: &mut Run, name: &str, code: &str) {
        let Some(step) = run.steps.get_mut(name) else {
            return;
        };
        step.status = StepStatus::Failed;
        step.reason = Some(code.to_owned());
        if step.started > step.finished {
            // A group already ended or cancelling has no run of this label left to stop.
            let _done = host.cancel_label(&run.head.id, name);
        }
    }

    /// Starts the next runs of a running step, as many as its parallelism, the room, the budget
    /// and the decision allow.
    pub(crate) fn wave(
        &self,
        host: &mut impl Host,
        meta: &mut Meta,
        run: &mut Run,
        (plan, name): (&Plan, &str),
        d: &mut Decision,
    ) -> Result<(), RowError> {
        let id = run.head.id.clone();
        let Some(row) = run.steps.get(name).cloned() else {
            return Ok(());
        };
        let stopped = run.head.cancel_requested
            || run.head.stopping
            || row.capped
            || row.failed_items > row.fan.allowed;
        let left = row.fan.total.saturating_sub(row.started);
        if stopped || left == 0 || row.status != StepStatus::Running {
            let _was = meta.waiting.remove(&id);
            return Ok(());
        }
        let step = plan.pipeline.steps.get(name);
        let active = row.started.saturating_sub(row.finished);
        let parallel = step
            .and_then(|s| s.max_parallel)
            .map_or(u32::MAX, |m| m.saturating_sub(active));
        let want = left.min(parallel);
        let pool = step.and_then(|s| s.pool.as_deref());
        let room = host.room(pool).runs.max(u32::from(active == 0));
        let admitted = want.min(room);
        let affordable = host
            .budget(&id)
            .map_or(u32::MAX, |b| afford(b.left, row.unit));
        let mut capped = affordable < admitted;
        let mut held = admitted < want;
        let caps = match caps_of(host, plan, run, name) {
            Ok(caps) => caps,
            Err(code) => {
                self.fail_running(host, run, name, code);
                return Ok(());
            }
        };
        for index in row.started..row.started + admitted.min(affordable) {
            let spec = match build_run(plan, run, name, index, caps) {
                Ok(spec) => spec,
                Err(code) => {
                    self.fail_running(host, run, name, code);
                    return Ok(());
                }
            };
            let bytes = start_bytes(&spec);
            if bytes > DECISION_START_BYTES {
                self.fail_running(host, run, name, "RUN_TOO_LARGE");
                return Ok(());
            }
            if bytes > d.bytes {
                held = true;
                break;
            }
            let hit = match host.start(&id, &spec) {
                Ok(started) => started.cached,
                // The node holds this index already, so it is started; never start it again.
                Err(Refusal::IndexTaken) => None,
                Err(Refusal::NoRoom | Refusal::TooManyStarts) => {
                    held = true;
                    break;
                }
                Err(Refusal::OverBudget) => {
                    capped = true;
                    break;
                }
                Err(other) => {
                    self.fail_running(host, run, name, other.code());
                    return Ok(());
                }
            };
            d.bytes -= bytes;
            if let Some(step) = run.steps.get_mut(name) {
                step.started += 1;
            }
            if let Some(item) = hit {
                self.record(host, run, &item)?;
            }
        }
        if capped {
            if let Some(step) = run.steps.get_mut(name) {
                step.capped = true;
                let _first = step.reason.get_or_insert_with(|| COST_CAP.to_owned());
            }
        }
        if held && !capped {
            let _new = meta.waiting.insert(id);
        } else {
            let _was = meta.waiting.remove(&id);
        }
        self.settle_step(host, run, name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::host::{Input, ItemState, Refusal, Source, Splice, Units};
    use crate::mock::MAX_ACTIVE_RUNS;
    use crate::rows::{RunState, StepStatus};
    use crate::testkit::{Sim, CAPS};

    const HEAD: &str = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: p\n";

    fn yaml(body: &str) -> String {
        format!("{HEAD}{body}")
    }

    fn fan_out(extra: &str) -> String {
        yaml(&format!(
            "inputs:\n  docs: {{ kind: files }}\nsteps:\n  each: {{ method: m, forEach: inputs.docs, maxItems: 10000{extra} }}\n"
        ))
    }

    #[test]
    fn a_plain_step_runs_once_and_its_dependent_after_it() {
        let mut sim = Sim::new();
        let src = yaml("steps:\n  a: { method: m }\n  b: { method: m, needs: [a] }\n");
        let g = sim.open(&src, &[], &[]).unwrap();
        assert_eq!(sim.host.active(&g), [("a".to_owned(), 0)]);
        assert_eq!(sim.step(&g, "b").status, StepStatus::Pending);
        let spec = sim.spec(&g, "a", 0);
        assert_eq!(
            (spec.method.as_str(), spec.module.clone(), spec.limits),
            ("m", None, Some(CAPS))
        );
        assert!(spec.args.is_empty() && spec.inputs.is_empty() && spec.cache);
        sim.finish_all(&g);
        assert_eq!(sim.host.active(&g), [("b".to_owned(), 0)]);
        sim.finish_all(&g);
        assert_eq!(sim.head(&g).state, RunState::Succeeded);
    }

    #[test]
    fn a_fan_out_over_an_input_starts_a_run_per_item_with_its_declared_file() {
        let mut sim = Sim::new();
        let g = sim.open(&fan_out(""), &[("docs", 3)], &[]).unwrap();
        for i in 0..3 {
            assert_eq!(sim.spec(&g, "each", i).inputs, [Input::Declared(i)]);
        }
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.status, row.fan.total, row.started),
            (StepStatus::Running, 3, 3)
        );
        assert_eq!(
            sim.host.groups[&g].policy.inputs,
            ["docs0", "docs1", "docs2"]
        );
    }

    #[test]
    fn a_batch_carries_its_items_and_the_last_one_the_rest() {
        let mut sim = Sim::new();
        let src = fan_out(", batch: 2, args: { files: item }");
        let g = sim.open(&src, &[("docs", 5)], &[]).unwrap();
        assert_eq!(sim.step(&g, "each").fan.total, 3);
        let first = sim.spec(&g, "each", 0);
        assert_eq!(first.inputs, [Input::Declared(0), Input::Declared(1)]);
        let item = |from, count, list| Splice {
            pointer: "/files".into(),
            source: Source::Inputs { from, count },
            list,
        };
        assert_eq!(first.splices, [item(0, 2, true)]);
        assert_eq!(first.args, br#"{"files":null}"#);
        let last = sim.spec(&g, "each", 2);
        assert_eq!(
            (last.inputs.as_slice(), last.splices.as_slice()),
            (&[Input::Declared(4)][..], &[item(0, 1, false)][..])
        );
    }

    #[test]
    fn max_parallel_holds_the_wave_and_each_final_refills_it() {
        let mut sim = Sim::new();
        let g = sim
            .open(&fan_out(", maxParallel: 2"), &[("docs", 5)], &[])
            .unwrap();
        assert_eq!(sim.host.active(&g).len(), 2);
        let _i = sim.finish(&g, "each", 0, ItemState::Done);
        sim.deliver_all();
        assert_eq!(sim.host.active(&g).len(), 2);
        assert_eq!(sim.step(&g, "each").started, 3);
        while !sim.host.active(&g).is_empty() {
            sim.finish_all(&g);
        }
        assert_eq!(sim.head(&g).state, RunState::Succeeded);
    }

    #[test]
    fn a_wave_takes_the_free_slots_and_finals_start_the_rest() {
        let mut sim = Sim::new();
        let g = sim.open(&fan_out(""), &[("docs", 100)], &[]).unwrap();
        assert_eq!(sim.step(&g, "each").started, MAX_ACTIVE_RUNS);
        while !sim.host.active(&g).is_empty() {
            sim.finish_all(&g);
        }
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.started, row.finished, row.status),
            (100, 100, StepStatus::Succeeded)
        );
    }

    #[test]
    fn no_room_holds_the_wave_but_an_idle_step_starts_one_run() {
        let mut sim = Sim::new();
        sim.host.room_cap = Some(0);
        let g = sim.open(&fan_out(""), &[("docs", 3)], &[]).unwrap();
        assert_eq!(sim.step(&g, "each").started, 1);
        assert!(sim.lib.meta(&sim.host).unwrap().waiting.contains(&g));
        sim.host.room_cap = None;
        sim.tick().unwrap();
        assert_eq!(sim.step(&g, "each").started, 3);
        assert!(!sim.lib.meta(&sim.host).unwrap().waiting.contains(&g));
    }

    #[test]
    fn a_final_of_one_run_moves_another_runs_held_wave() {
        let mut sim = Sim::new();
        let one = sim
            .open(&fan_out(""), &[("docs", MAX_ACTIVE_RUNS)], &[])
            .unwrap();
        let two = sim.open(&fan_out(""), &[("docs", 2)], &[]).unwrap();
        assert_eq!(sim.step(&two, "each").started, 0);
        let _i = sim.finish(&one, "each", 0, ItemState::Done);
        sim.deliver_all();
        assert_eq!(sim.step(&two, "each").started, 1);
    }

    #[test]
    fn a_refused_start_keeps_the_starts_before_it_and_waits() {
        let mut sim = Sim::new();
        sim.host.refuse.extend([Refusal::NoRoom]);
        let g = sim.open(&fan_out(""), &[("docs", 3)], &[]).unwrap();
        assert_eq!(sim.step(&g, "each").started, 0);
        sim.tick().unwrap();
        assert_eq!(sim.step(&g, "each").started, 3);
    }

    #[test]
    fn a_start_the_node_refuses_for_good_fails_the_step_with_its_code() {
        let mut sim = Sim::new();
        sim.host
            .refuse
            .extend([Refusal::Other("RUN_INPUTS_TOO_LARGE".into())]);
        let g = sim.open(&fan_out(""), &[("docs", 3)], &[]).unwrap();
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.status, row.reason.as_deref()),
            (StepStatus::Failed, Some("RUN_INPUTS_TOO_LARGE"))
        );
        assert_eq!(sim.head(&g).state, RunState::Failed);
    }

    #[test]
    fn an_index_the_node_holds_already_is_counted_never_started_again() {
        let mut sim = Sim::new();
        let g = sim
            .open(&fan_out(", maxParallel: 1"), &[("docs", 2)], &[])
            .unwrap();
        sim.start(&g, "each", 1);
        let _i = sim.finish(&g, "each", 0, ItemState::Done);
        sim.deliver_all();
        assert_eq!(sim.step(&g, "each").started, 2);
        assert_eq!(sim.host.counts.starts, 2);
        sim.finish_all(&g);
        assert_eq!(sim.head(&g).state, RunState::Succeeded);
    }

    #[test]
    fn too_many_items_fail_the_step_before_any_run_and_none_skips_it() {
        let mut sim = Sim::new();
        let src = yaml("inputs:\n  docs: { kind: files }\nsteps:\n  each: { method: m, forEach: inputs.docs, maxItems: 2 }\n  after: { method: m, needs: [each] }\n");
        let g = sim.open(&src, &[("docs", 3)], &[]).unwrap();
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.status, row.reason.as_deref()),
            (StepStatus::Failed, Some("TOO_MANY_ITEMS"))
        );
        assert_eq!(sim.step(&g, "after").status, StepStatus::UpstreamFailed);
        assert_eq!(sim.host.counts.starts, 0);
        let g = sim.open(&src, &[("docs", 0)], &[]).unwrap();
        assert_eq!(sim.step(&g, "each").status, StepStatus::Skipped);
        assert_eq!(sim.host.active(&g), [("after".to_owned(), 0)]);
    }

    #[test]
    fn a_fan_out_over_outputs_and_a_collect_name_them_by_position() {
        let mut sim = Sim::new();
        let src = yaml("inputs:\n  docs: { kind: files }\nsteps:\n  split: { method: m, forEach: inputs.docs, maxItems: 10 }\n  each: { method: m, forEach: split.outputs, maxItems: 100, batch: 2 }\n  all: { method: m, collect: each.outputs, inputs: [inputs.docs] }\n");
        let g = sim.open(&src, &[("docs", 2)], &[]).unwrap();
        let _i = sim
            .host
            .finish(&g, "split", 0, ItemState::Done, 3, Units::default());
        let _i = sim
            .host
            .finish(&g, "split", 1, ItemState::Done, 2, Units::default());
        sim.deliver_all();
        assert_eq!(sim.step(&g, "each").fan.total, 3);
        let outputs = |label: &str, from, count| Input::Outputs {
            label: label.into(),
            from,
            count,
        };
        assert_eq!(sim.spec(&g, "each", 1).inputs, [outputs("split", 2, 2)]);
        assert_eq!(sim.spec(&g, "each", 2).inputs, [outputs("split", 4, 1)]);
        sim.finish_all(&g);
        let all = sim.spec(&g, "all", 0);
        assert_eq!(
            all.inputs,
            [
                outputs("each", 0, 3),
                Input::Declared(0),
                Input::Declared(1)
            ]
        );
    }

    #[test]
    fn results_reach_args_through_splices_never_through_the_library() {
        let mut sim = Sim::new();
        let src = yaml("params:\n  lang: { type: string, default: en }\nsteps:\n  a: { method: m }\n  b: { method: m, forEach: a.results, maxItems: 10, args: { x: item, lang: params.lang, first: a.result, all: [a.results] } }\n");
        let g = sim.open(&src, &[], &[]).unwrap();
        sim.finish_all(&g);
        let b = sim.spec(&g, "b", 0);
        assert_eq!(
            b.args,
            br#"{"all":[null],"first":null,"lang":"en","x":null}"#
        );
        let results = |from, count| Source::Results {
            label: "a".into(),
            from,
            count,
        };
        let splice = |pointer: &str, source, list| Splice {
            pointer: pointer.into(),
            source,
            list,
        };
        assert_eq!(
            b.splices,
            [
                splice("/all/0", results(0, 1), true),
                splice("/first", results(0, 1), false),
                splice("/x", results(0, 1), false)
            ]
        );
        let g = sim.open(&src, &[], &[("lang", json!("fr"))]).unwrap();
        sim.finish_all(&g);
        assert!(String::from_utf8(sim.spec(&g, "b", 0).args)
            .unwrap()
            .contains(r#""lang":"fr""#));
    }

    #[test]
    fn an_unknown_module_or_method_fails_the_step() {
        let mut sim = Sim::new();
        let g = sim
            .open(&yaml("steps:\n  a: { method: nope }\n"), &[], &[])
            .unwrap();
        assert_eq!(sim.step(&g, "a").reason.as_deref(), Some("UNKNOWN_METHOD"));
        let g = sim
            .open(
                &yaml("steps:\n  a: { method: m, module: com.acme.x }\n"),
                &[],
                &[],
            )
            .unwrap();
        assert_eq!(sim.step(&g, "a").reason.as_deref(), Some("UNKNOWN_MODULE"));
    }

    #[test]
    fn a_module_step_names_its_module_and_self_names_the_release() {
        let mut sim = Sim::new();
        let _prev = sim
            .host
            .methods
            .insert(Some("com.acme.x".into()), [("m".to_owned(), CAPS)].into());
        let g = sim.open(&yaml("steps:\n  a: { method: m, module: com.acme.x }\n  b: { method: m, module: self }\n"), &[], &[]).unwrap();
        assert_eq!(sim.spec(&g, "a", 0).module.as_deref(), Some("com.acme.x"));
        assert_eq!(sim.spec(&g, "b", 0).module, None);
        assert_eq!(sim.host.groups[&g].policy.modules, ["com.acme.x"]);
    }

    #[test]
    fn limits_lower_the_caps_a_run_asks_for() {
        let mut sim = Sim::new();
        let g = sim
            .open(
                &yaml("steps:\n  a: { method: m, limits: { fuel: 5, wallSecs: 1 } }\n"),
                &[],
                &[],
            )
            .unwrap();
        let caps = sim.spec(&g, "a", 0).limits.unwrap();
        assert_eq!(
            (caps.fuel, caps.wall_secs, caps.memory_mib),
            (5, 1, CAPS.memory_mib)
        );
        assert_eq!(
            sim.step(&g, "a").unit,
            Units {
                fuel: 5,
                wall_ms: 1000
            }
        );
    }

    #[test]
    fn a_budget_that_keeps_runs_out_stops_the_step_as_cost_capped() {
        let mut sim = Sim::new();
        sim.budget = Some(Units {
            fuel: CAPS.fuel * 2,
            wall_ms: 60_000,
        });
        let g = sim.open(&fan_out(""), &[("docs", 3)], &[]).unwrap();
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.started, row.capped, row.status),
            (2, true, StepStatus::Running)
        );
        sim.finish_all(&g);
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.status, row.reason.as_deref()),
            (StepStatus::Failed, Some("COST_CAP"))
        );
    }

    #[test]
    fn a_step_failed_mid_wave_stops_its_runs_still_going() {
        let mut sim = Sim::new();
        let g = sim
            .open(&fan_out(", maxParallel: 2"), &[("docs", 3)], &[])
            .unwrap();
        sim.host
            .refuse
            .extend([Refusal::Other("BAD_SPLICE".into())]);
        let _i = sim.finish(&g, "each", 0, ItemState::Done);
        sim.deliver();
        assert!(sim.host.active(&g).is_empty());
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.status, row.reason.as_deref()),
            (StepStatus::Failed, Some("BAD_SPLICE"))
        );
    }

    #[test]
    fn an_over_budget_refusal_stops_the_step_as_cost_capped() {
        let mut sim = Sim::new();
        sim.host.refuse.extend([Refusal::OverBudget]);
        let g = sim.open(&fan_out(""), &[("docs", 2)], &[]).unwrap();
        let row = sim.step(&g, "each");
        assert_eq!(
            (row.status, row.reason.as_deref()),
            (StepStatus::Failed, Some("COST_CAP"))
        );
    }

    #[test]
    fn a_memo_hit_is_recorded_from_its_start_once() {
        let mut sim = Sim::new();
        let _new = sim.host.memo.insert(("m".into(), Vec::new()));
        let g = sim
            .open(&yaml("steps:\n  a: { method: m }\n"), &[], &[])
            .unwrap();
        let row = sim.step(&g, "a");
        assert_eq!(
            (row.status, row.cached_count, row.finished),
            (StepStatus::Succeeded, 1, 1)
        );
        assert_eq!(sim.head(&g).lw, 1);
        sim.tick().unwrap();
        assert_eq!(sim.step(&g, "a").finished, 1);
        let g = sim
            .open(
                &yaml("steps:\n  a: { method: m, cache: false }\n"),
                &[],
                &[],
            )
            .unwrap();
        assert_eq!(sim.step(&g, "a").cached_count, 0);
    }

    #[test]
    fn a_run_past_the_input_bound_fails_the_step() {
        let mut sim = Sim::new();
        let src = yaml("steps:\n  each: { method: m, forEach: inputs.docs, maxItems: 1 }\n  all: { method: m, collect: each.outputs }\ninputs:\n  docs: { kind: files }\n");
        let g = sim.open(&src, &[("docs", 1)], &[]).unwrap();
        let _i = sim
            .host
            .finish(&g, "each", 0, ItemState::Done, 10_001, Units::default());
        sim.deliver_all();
        assert_eq!(
            sim.step(&g, "all").reason.as_deref(),
            Some("TOO_MANY_INPUTS")
        );
    }

    #[test]
    fn args_past_their_bound_fail_the_step() {
        let mut sim = Sim::new();
        let src = yaml("params:\n  big: { type: string }\nsteps:\n  a: { method: m, args: { x: params.big } }\n");
        let g = sim
            .open(&src, &[], &[("big", json!("x".repeat(70 * 1024)))])
            .unwrap();
        assert_eq!(sim.step(&g, "a").reason.as_deref(), Some("ARGS_TOO_LARGE"));
    }

    #[test]
    fn a_callback_starts_fewer_bytes_than_a_call() {
        let mut sim = Sim::new();
        let src = fan_out(", args: { pad: params.pad }")
            .replace("inputs:\n", "params:\n  pad: { type: string }\ninputs:\n");
        let pad = json!("x".repeat(60 * 1024));
        let g = sim.open(&src, &[("docs", 40)], &[("pad", pad)]).unwrap();
        let by_call = sim.step(&g, "each").started;
        assert_eq!(by_call, 14);
        let _i = sim.finish(&g, "each", 0, ItemState::Done);
        sim.deliver_all();
        assert_eq!(sim.step(&g, "each").started - by_call, 4);
    }

    #[test]
    fn a_run_whose_definition_is_gone_fails_its_unfinished_steps() {
        let mut sim = Sim::new();
        let src = yaml("steps:\n  a: { method: m }\n  b: { method: m, needs: [a] }\n");
        let g = sim.open(&src, &[], &[]).unwrap();
        let hash = sim.head(&g).hash;
        let _gone = sim.host.rows.remove(format!("p/def/{hash}").as_bytes());
        sim.finish_all(&g);
        let b = sim.step(&g, "b");
        assert_eq!(
            (b.status, b.reason.as_deref()),
            (StepStatus::Failed, Some("PIPELINE_UNAVAILABLE"))
        );
        assert_eq!(sim.head(&g).state, RunState::Failed);
    }

    #[test]
    fn fail_fast_cancels_pending_steps_and_stops_running_ones() {
        let mut sim = Sim::new();
        let src = yaml("failFast: true\nsteps:\n  a: { method: m }\n  b: { method: m, needs: [a] }\n  c: { method: m }\n");
        let g = sim.open(&src, &[], &[]).unwrap();
        let _i = sim.finish(&g, "a", 0, ItemState::Failed);
        sim.deliver_all();
        assert_eq!(sim.step(&g, "b").status, StepStatus::Cancelled);
        let c = sim.step(&g, "c");
        assert_eq!(
            (c.status, c.reason.as_deref()),
            (StepStatus::Failed, Some("cancelled"))
        );
        assert_eq!(sim.head(&g).state, RunState::Failed);
    }

    #[test]
    fn a_definition_is_kept_while_a_run_record_names_it() {
        let mut sim = Sim::new();
        let old = sim
            .open(&yaml("steps:\n  old: { method: m }\n"), &[], &[])
            .unwrap();
        sim.finish_all(&old);
        let src = yaml("steps:\n  a: { method: m }\n");
        let json = String::from_utf8(calimero_pipeline::canonical_json(
            &calimero_pipeline::compile(&src).unwrap(),
        ))
        .unwrap();
        let old_json = String::from_utf8(calimero_pipeline::canonical_json(
            &calimero_pipeline::compile(&yaml("steps:\n  old: { method: m }\n")).unwrap(),
        ))
        .unwrap();
        let (h, old_h) = (
            crate::testkit::hash_of(&json),
            crate::testkit::hash_of(&old_json),
        );
        for _ in 0..crate::FINISHED_PIPELINE_RUNS_KEPT {
            assert!(sim.lib.def(&sim.host, &old_h).unwrap().is_some());
            let g = sim.open(&src, &[], &[]).unwrap();
            sim.finish_all(&g);
        }
        assert!(sim.lib.def(&sim.host, &old_h).unwrap().is_none());
        let refs = sim.lib.def(&sim.host, &h).unwrap().unwrap().refs;
        assert_eq!(refs as usize, crate::FINISHED_PIPELINE_RUNS_KEPT);
    }
}
