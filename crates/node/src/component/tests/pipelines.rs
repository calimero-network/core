//! How a replica applies the pipeline entries: every rule is judged on the record, the entry and
//! the app's blobs alone.

use calimero_collections::encoding::key::KeyPart;
use ed25519_dalek::SigningKey;

use super::runs::{
    job_key, leader, out, report, signed_timeout, started, why, World, DIGEST, INPUT,
};
use super::*;
use crate::component::pipelines::{
    BAD_START, BUDGET_EXHAUSTED, CACHE_GONE, CANCELLING, COST_CAP, DECIDED, INPUT_NOT_HELD,
    KEY_TAKEN, KNOWN, NOT_FAN_OUT, NOT_NEXT, NOT_RUNNING, STEP_STOPPING, TOO_MANY_FAILURES,
};
use crate::component::{Units, UsageCap};
use crate::job_wire::{sign_report, FailReason, ReportStatus};

const PIPE: &str = "p1";

fn refs(w: &World, n: u8) -> u64 {
    w.r.machine.state.component.blobs.records[&FileMark::fixture_id(n)].refs
}

fn start_entry(id: &str, steps: &[&str]) -> PipelineStartEntry {
    PipelineStartEntry {
        id: id.into(),
        pipeline: "demo".into(),
        version: "1.0.0".into(),
        hash: "ab".repeat(32),
        compute_bundle: "compute-v1".into(),
        modules: BTreeMap::new(),
        owner: "alice".into(),
        steps: steps.iter().map(|s| (*s).to_owned()).collect(),
        inputs: BTreeMap::from([("in".to_owned(), vec![fid(INPUT)])]),
        params: BTreeMap::new(),
        caller: Caller::Account {
            account: "a".into(),
        },
        payer: "account:alice".into(),
        fail_fast: false,
        cost: None,
        usage: None,
        retry_of: None,
        limits: BTreeMap::new(),
        key: None,
        secret_params: BTreeSet::new(),
        final_steps: None,
        retention: None,
        run_scope: None,
        own_uploads: false,
        ts_ms: 5,
    }
}

fn begin(w: &mut World, id: &str, steps: &[&str]) -> Applied {
    w.push(&ComponentCmd::PipelineStart(Box::new(start_entry(
        id, steps,
    ))))
}

fn step_run(pipeline: &str, step: &str, i: usize) -> StepRun {
    StepRun {
        run: format!("{pipeline}.{step}.{i}"),
        method: "digest".into(),
        args: Bytes(b"{}".to_vec()),
        inputs: vec![fid(INPUT)],
        caps: RunCaps {
            fuel: 5,
            memory_mib: 64,
            wall_secs: 7,
        },
        compute_bundle: None,
        cache_key: None,
        pool: None,
    }
}

fn decide(w: &mut World, run: &str, step: &str, decision: StepVerdict) -> Applied {
    w.push(&ComponentCmd::PipelineStep(Box::new(StepDecisionEntry {
        run: run.into(),
        step: step.into(),
        decision,
        ts_ms: 6,
    })))
}

fn start_step(w: &mut World, pipeline: &str, step: &str) -> Applied {
    let runs = vec![step_run(pipeline, step, 0)];
    decide(
        w,
        pipeline,
        step,
        StepVerdict::Start {
            runs,
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    )
}

fn pipeline(w: &World, id: &str) -> PipelineRun {
    w.r.machine.pipeline_run(id).expect("no pipeline run")
}

fn status(w: &World, id: &str, step: &str) -> StepStatus {
    pipeline(w, id).steps[step].status
}

/// A done final of `run` whose single output is file `n`.
fn done_with(w: &World, run: &str, signer: &SigningKey, n: u8) -> FinalEntry {
    let mut entry = w.done(run, signer);
    let outputs = vec![out(n)];
    let rep = report(run, entry.attempt, ReportStatus::Done, None, &outputs);
    entry.signature = Some(sign_report(signer, &DIGEST, &rep).unwrap());
    entry.report = Some(rep);
    entry.outputs = outputs;
    entry.result = Outcome::default();
    entry
}

/// A final of `run` that failed with a trap.
fn trapped(w: &World, run: &str, signer: &SigningKey) -> FinalEntry {
    let mut entry = w.done(run, signer);
    let rep = report(
        run,
        entry.attempt,
        ReportStatus::Failed,
        Some(FailReason::Trap),
        &[],
    );
    entry.signature = Some(sign_report(signer, &DIGEST, &rep).unwrap());
    entry.report = Some(rep);
    entry.outputs = Vec::new();
    entry.outcome = FinalOutcome::Failed {
        reason: FailedReason::Trap,
    };
    entry.result = Outcome::default();
    entry
}

fn run_done(w: &mut World, run: &str, n: u8) -> Applied {
    let k = job_key(1);
    let _a = w.assign(run, &k);
    let entry = done_with(w, run, &k, n);
    w.finish(entry)
}

#[test]
fn a_start_pins_the_inputs_and_records_every_step_pending() {
    let mut w = World::new();
    let before = refs(&w, INPUT);
    let a = begin(&mut w, PIPE, &["a", "b"]);
    assert!(!a.conflict && a.status == Status::Ok, "{a:?}");
    let p = pipeline(&w, PIPE);
    assert_eq!(p.state, PipelineState::Running);
    assert!(p.steps.values().all(|s| s.status == StepStatus::Pending));
    assert_eq!(w.r.machine.active_pipelines(), vec![PIPE.to_owned()]);
    assert_eq!(refs(&w, INPUT), before + 1);
}

#[test]
fn a_duplicate_start_a_missing_input_and_a_full_app_change_nothing() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let held = refs(&w, INPUT);
    assert_eq!(why(&begin(&mut w, PIPE, &["a", "b"])), KNOWN);
    assert_eq!(pipeline(&w, PIPE).steps.len(), 1);
    assert_eq!(refs(&w, INPUT), held);

    let mut missing = start_entry("p2", &["a"]);
    missing.inputs = BTreeMap::from([("in".to_owned(), vec![fid(0x77)])]);
    let a = w.push(&ComponentCmd::PipelineStart(Box::new(missing)));
    assert_eq!(why(&a), INPUT_NOT_HELD);
    assert!(w.r.machine.pipeline_run("p2").is_none());

    for i in 1..MAX_ACTIVE_PIPELINE_RUNS {
        assert!(begin(&mut w, &format!("q{i}"), &["a"]).status == Status::Ok);
    }
    assert_eq!(why(&begin(&mut w, "late", &["a"])), TOO_MANY_PIPELINE_RUNS);
    assert!(w.r.machine.pipeline_run("late").is_none());
}

#[test]
fn a_start_that_is_not_well_formed_is_refused() {
    let mut w = World::new();
    assert_eq!(why(&begin(&mut w, "a.b", &["a"])), BAD_START);
    assert_eq!(why(&begin(&mut w, PIPE, &[])), BAD_START);
    assert_eq!(why(&begin(&mut w, PIPE, &["x.y"])), BAD_START);
    assert!(w.r.machine.active_pipelines().is_empty());
}

#[test]
fn a_started_step_makes_a_linked_queued_run_with_the_pinned_bundle() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let a = start_step(&mut w, PIPE, "a");
    assert!(a.status == Status::Ok, "{a:?}");
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Running);
    assert_eq!(step.runs, vec!["p1.a.0".to_owned()]);
    let run = w.record("p1.a.0");
    assert_eq!(run.state, RunState::Queued);
    assert_eq!(run.compute_bundle.as_deref(), Some("compute-v1"));
    assert_eq!(run.result_method, "");
    assert_eq!(
        run.pipeline,
        Some(PipelineLink {
            run: PIPE.into(),
            step: "a".into(),
            index: 0,
        })
    );
    assert!(w.active().contains(&"p1.a.0".to_owned()));
}

#[test]
fn the_first_decision_for_a_step_wins() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = start_step(&mut w, PIPE, "a");
    let runs = w.active().len();
    let again = start_step(&mut w, PIPE, "a");
    assert_eq!(why(&again), DECIDED);
    let other = decide(&mut w, PIPE, "a", StepVerdict::Cancelled);
    assert_eq!(why(&other), DECIDED);
    assert_eq!(w.active().len(), runs);
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Running);
    assert_eq!(pipeline(&w, PIPE).steps["a"].runs.len(), 1);
}

#[test]
fn a_start_past_the_active_runs_is_refused_and_the_step_stays_pending() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    for i in 0..host::MAX_ACTIVE_RUNS {
        w.start(&format!("filler{i}"));
    }
    assert_eq!(w.active().len(), host::MAX_ACTIVE_RUNS);
    assert_eq!(why(&start_step(&mut w, PIPE, "a")), NO_ROOM);
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Pending);
    assert!(w.r.machine.run_record("p1.a.0").is_none());
}

#[test]
fn a_start_that_can_never_work_fails_the_step() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b", "c"]);
    let mut gone = step_run(PIPE, "a", 0);
    gone.inputs = vec![fid(0x77)];
    let _d = decide(
        &mut w,
        PIPE,
        "a",
        StepVerdict::Start {
            runs: vec![gone],
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Failed);
    assert_eq!(
        pipeline(&w, PIPE).steps["a"].reason.as_deref(),
        Some("INPUT_NOT_HELD")
    );
    let mut wrong_id = step_run(PIPE, "b", 0);
    wrong_id.run = "elsewhere".into();
    let _d = decide(
        &mut w,
        PIPE,
        "b",
        StepVerdict::Start {
            runs: vec![wrong_id],
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    assert_eq!(
        pipeline(&w, PIPE).steps["b"].reason.as_deref(),
        Some("BAD_START")
    );
    assert!(w.r.machine.run_record("elsewhere").is_none());
    let _d = decide(
        &mut w,
        PIPE,
        "c",
        StepVerdict::Failed {
            reason: "TOO_MANY_INPUTS".into(),
        },
    );
    assert_eq!(
        pipeline(&w, PIPE).steps["c"].reason.as_deref(),
        Some("TOO_MANY_INPUTS")
    );
}

#[test]
fn a_final_of_a_linked_run_settles_its_step_and_pins_its_outputs() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = start_step(&mut w, PIPE, "a");
    let a = run_done(&mut w, "p1.a.0", 1);
    assert!(a.status == Status::Ok && !a.conflict, "{a:?}");
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Succeeded);
    assert_eq!(step.outputs().count(), 1);
    assert_eq!(step.outputs().next().unwrap().id, out(1).id);
    assert_eq!(step.result(), Some(&Bytes(b"\"ok\"".to_vec())));
    assert_eq!(refs(&w, 1), 1);
    assert_eq!(pipeline(&w, PIPE).state, PipelineState::Running);
}

#[test]
fn every_step_settled_ends_the_run_succeeded_and_keeps_its_holds() {
    let mut w = World::new();
    let base = refs(&w, INPUT);
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    let _s = decide(&mut w, PIPE, "b", StepVerdict::Skipped);
    let p = pipeline(&w, PIPE);
    assert_eq!(p.state, PipelineState::Succeeded);
    assert_eq!(p.end_ts_ms, Some(6));
    assert!(w.r.machine.active_pipelines().is_empty());
    assert_eq!(refs(&w, INPUT), base + 1);
    assert_eq!(
        refs(&w, 1),
        1,
        "inputs and outputs stay pinned while the record is kept"
    );
}

#[test]
fn a_failed_step_lets_its_dependents_be_upstream_failed_and_fails_the_run() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = start_step(&mut w, PIPE, "a");
    let k = job_key(1);
    let _t = w.assign("p1.a.0", &k);
    let end = trapped(&w, "p1.a.0", &k);
    let _f = w.finish(end);
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Failed);
    assert_eq!(step.reason.as_deref(), Some("trap"));
    assert_eq!(pipeline(&w, PIPE).state, PipelineState::Running);
    let a = decide(&mut w, PIPE, "b", StepVerdict::UpstreamFailed);
    assert!(a.status == Status::Ok, "{a:?}");
    let p = pipeline(&w, PIPE);
    assert_eq!(p.steps["b"].status, StepStatus::UpstreamFailed);
    assert_eq!(p.state, PipelineState::Failed);
}

#[test]
fn a_cancel_flags_the_running_runs_and_refuses_new_starts() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = start_step(&mut w, PIPE, "a");
    let a = w.push(&ComponentCmd::PipelineCancel(Box::new(
        PipelineCancelEntry {
            run: PIPE.into(),
            ts_ms: 7,
        },
    )));
    assert!(a.status == Status::Ok, "{a:?}");
    assert!(pipeline(&w, PIPE).cancel_requested);
    assert!(w.record("p1.a.0").cancel_requested);
    assert_eq!(why(&start_step(&mut w, PIPE, "b")), CANCELLING);
    let _c = decide(&mut w, PIPE, "b", StepVerdict::Cancelled);
    let end = leader(&w, "p1.a.0", FinalOutcome::Cancelled);
    let _f = w.finish(end);
    let p = pipeline(&w, PIPE);
    assert_eq!(p.steps["a"].status, StepStatus::Failed);
    assert_eq!(p.steps["a"].reason.as_deref(), Some("cancelled"));
    assert_eq!(p.steps["b"].status, StepStatus::Cancelled);
    assert_eq!(p.state, PipelineState::Cancelled);
}

/// The leader re-proposes a start or cancel whose answer was lost: the repeat answers as the
/// first did and changes nothing, so the caller never hears "not started" for a started run.
#[test]
fn a_repeated_start_or_cancel_of_the_same_run_answers_ok_and_changes_nothing() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let held = refs(&w, INPUT);
    let again = begin(&mut w, PIPE, &["a", "b"]);
    assert!(again.status == Status::Ok, "{again:?}");
    assert_eq!(refs(&w, INPUT), held);
    assert_eq!(w.r.machine.active_pipelines(), vec![PIPE.to_owned()]);

    let cancel = |w: &mut World| {
        w.push(&ComponentCmd::PipelineCancel(Box::new(
            PipelineCancelEntry {
                run: PIPE.into(),
                ts_ms: 7,
            },
        )))
    };
    assert!(cancel(&mut w).status == Status::Ok);
    let repeat = cancel(&mut w);
    assert!(repeat.status == Status::Ok, "{repeat:?}");
    assert!(pipeline(&w, PIPE).cancel_requested);
    let _a = decide(&mut w, PIPE, "a", StepVerdict::Cancelled);
    let _b = decide(&mut w, PIPE, "b", StepVerdict::Cancelled);
    let ended = pipeline(&w, PIPE);
    assert_eq!(ended.state, PipelineState::Cancelled);
    // The run ended: a repeat of its cancel or its start still answers as the first did.
    assert!(cancel(&mut w).status == Status::Ok);
    assert!(begin(&mut w, PIPE, &["a", "b"]).status == Status::Ok);
    assert_eq!(pipeline(&w, PIPE).end_ts_ms, ended.end_ts_ms);
    assert!(w.r.machine.active_pipelines().is_empty());
}

#[test]
fn a_cancel_of_an_unknown_or_ended_run_changes_nothing() {
    let mut w = World::new();
    let cancel = |w: &mut World, run: &str| {
        w.push(&ComponentCmd::PipelineCancel(Box::new(
            PipelineCancelEntry {
                run: run.into(),
                ts_ms: 7,
            },
        )))
    };
    assert_eq!(why(&cancel(&mut w, "nope")), NOT_RUNNING);
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = decide(&mut w, PIPE, "a", StepVerdict::Skipped);
    assert_eq!(why(&cancel(&mut w, PIPE)), NOT_RUNNING);
    assert!(!pipeline(&w, PIPE).cancel_requested);
}

#[test]
fn a_dropped_pipeline_run_releases_the_holds_on_its_outputs() {
    let mut w = World::new();
    let _a = begin(&mut w, "first", &["a"]);
    let _s = start_step(&mut w, "first", "a");
    let _r = run_done(&mut w, "first.a.0", 1);
    assert_eq!(pipeline(&w, "first").state, PipelineState::Succeeded);
    assert_eq!(refs(&w, 1), 1);
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("first").is_none());
    assert_eq!(refs(&w, 1), 0);
    assert!(w.r.machine.pipeline_run("n0").is_some());
}

/// A keyed start's key names its run while the app keeps it, so another start with the key is
/// refused; once the run is dropped the key is free and a new run under a new id takes it.
#[test]
fn a_start_key_names_its_run_until_the_run_is_dropped() {
    let mut w = World::new();
    let keyed = |id: &str| {
        ComponentCmd::PipelineStart(Box::new(PipelineStartEntry {
            key: Some("k".into()),
            ..start_entry(id, &["a"])
        }))
    };
    let _a = w.push(&keyed("first"));
    assert_eq!(w.r.machine.keyed_pipeline("k").as_deref(), Some("first"));
    assert_eq!(why(&w.push(&keyed("second"))), KEY_TAKEN);
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    assert_eq!(
        why(&w.push(&keyed("second"))),
        KEY_TAKEN,
        "an ended run keeps it"
    );
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("first").is_none());
    assert_eq!(
        w.r.machine.keyed_pipeline("k"),
        None,
        "dropped with its run"
    );
    let again = w.push(&keyed("second"));
    assert_eq!(again.status, Status::Ok, "{again:?}");
    assert_eq!(w.r.machine.keyed_pipeline("k").as_deref(), Some("second"));
}

#[test]
fn a_pipeline_run_holds_its_inputs_until_its_record_is_dropped() {
    let mut w = World::new();
    let base = refs(&w, INPUT);
    let _a = begin(&mut w, "first", &["a"]);
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    assert_eq!(pipeline(&w, "first").state, PipelineState::Succeeded);
    assert_eq!(
        refs(&w, INPUT),
        base + 1,
        "an ended run still holds its input"
    );
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("first").is_none());
    let kept = u64::try_from(FINISHED_PIPELINE_RUNS_KEPT).unwrap();
    assert_eq!(
        refs(&w, INPUT),
        base + kept,
        "the dropped run released its hold"
    );
}

#[test]
fn the_entries_have_a_fixed_wire_shape() {
    let start = ComponentCmd::PipelineStart(Box::new(start_entry(PIPE, &["a"])));
    let v: Value = serde_json::to_value(&start).unwrap();
    assert_eq!(v["op"], "pipelineStart");
    assert_eq!(v["args"]["computeBundle"], "compute-v1");
    let step = ComponentCmd::PipelineStep(Box::new(StepDecisionEntry {
        run: PIPE.into(),
        step: "a".into(),
        decision: StepVerdict::Failed { reason: "X".into() },
        ts_ms: 1,
    }));
    let v: Value = serde_json::to_value(&step).unwrap();
    assert_eq!(v["op"], "pipelineStep");
    assert_eq!(
        v["args"]["decision"],
        serde_json::json!({ "kind": "failed", "reason": "X" })
    );
    let cancel = ComponentCmd::PipelineCancel(Box::new(PipelineCancelEntry {
        run: PIPE.into(),
        ts_ms: 1,
    }));
    assert_eq!(
        serde_json::to_value(&cancel).unwrap()["op"],
        "pipelineCancel"
    );
}

#[test]
fn a_head_without_pipelines_reads_and_writes_as_before() {
    let head = ComponentHead::default();
    let v: Value = serde_json::to_value(&head).unwrap();
    assert!(v.get("activePipelines").is_none() && v.get("finishedPipelines").is_none());
    let back: ComponentHead = serde_json::from_value(v).unwrap();
    assert!(back.active_pipelines.is_empty());
}

/// Runs `from..to` of `step`, one item each.
fn runs_of(pipeline: &str, step: &str, from: usize, to: usize) -> Vec<StepRun> {
    (from..to).map(|i| step_run(pipeline, step, i)).collect()
}

/// Starts `step` as a fan-out of `total` runs of one item, `allowed` of which may fail, with the
/// first `first` runs.
fn fan_start(w: &mut World, step: &str, total: u32, allowed: u32, first: usize) -> Applied {
    let fan = FanOut {
        total,
        items: total,
        batch: 1,
        allowed,
    };
    let runs = runs_of(PIPE, step, 0, first);
    decide(
        w,
        PIPE,
        step,
        StepVerdict::Start {
            runs,
            fan,
            cached: Vec::new(),
        },
    )
}

fn more(w: &mut World, step: &str, from: usize, to: usize) -> Applied {
    let runs = runs_of(PIPE, step, from, to);
    decide(
        w,
        PIPE,
        step,
        StepVerdict::More {
            runs,
            cached: Vec::new(),
        },
    )
}

/// A done final of `run` with output `n` and `result`.
fn run_done_with_result(w: &mut World, run: &str, n: u8, result: &[u8]) -> Applied {
    let k = job_key(1);
    let _a = w.assign(run, &k);
    let mut entry = done_with(w, run, &k, n);
    if let Some(rep) = entry.report.as_mut() {
        rep.result = result.to_vec();
        entry.signature = Some(sign_report(&k, &DIGEST, rep).unwrap());
    }
    w.finish(entry)
}

fn run_failed(w: &mut World, run: &str) -> Applied {
    let k = job_key(1);
    let _a = w.assign(run, &k);
    let end = trapped(w, run, &k);
    w.finish(end)
}

#[test]
fn more_runs_continue_a_running_fan_out_in_index_order() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    assert_eq!(why(&more(&mut w, "a", 0, 1)), NOT_FAN_OUT, "pending");
    let a = fan_start(&mut w, "a", 5, 0, 2);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(pipeline(&w, PIPE).steps["a"].fan.total, 5);
    assert_eq!(why(&more(&mut w, "a", 3, 4)), NOT_NEXT, "a gap");
    assert_eq!(why(&more(&mut w, "a", 0, 2)), NOT_NEXT, "already created");
    assert_eq!(why(&more(&mut w, "a", 2, 6)), NOT_NEXT, "past the total");
    let a = more(&mut w, "a", 2, 4);
    assert!(a.status == Status::Ok, "{a:?}");
    let runs = &pipeline(&w, PIPE).steps["a"].runs;
    assert_eq!(runs.len(), 4);
    assert_eq!(runs[3], "p1.a.3");
    assert_eq!(why(&more(&mut w, "a", 2, 4)), NOT_NEXT, "a re-proposal");
    assert_eq!(w.record("p1.a.3").pipeline.unwrap().index, 3);
    let a = more(&mut w, "a", 4, 5);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(why(&more(&mut w, "a", 5, 6)), NOT_NEXT, "no index left");
    assert_eq!(why(&more(&mut w, "b", 0, 1)), NOT_FAN_OUT, "b is pending");
}

#[test]
fn more_runs_are_refused_for_a_settled_step_and_a_full_app() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    for i in 0..host::MAX_ACTIVE_RUNS - 1 {
        w.start(&format!("filler{i}"));
    }
    assert_eq!(why(&more(&mut w, "a", 1, 2)), crate::component::NO_ROOM);
    assert_eq!(pipeline(&w, PIPE).steps["a"].runs.len(), 1);
    let _f = run_failed(&mut w, "p1.a.0");
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Failed);
    assert_eq!(why(&more(&mut w, "a", 1, 2)), NOT_FAN_OUT, "settled");
}

#[test]
fn outputs_and_results_are_in_item_order_whatever_order_runs_finish() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = fan_start(&mut w, "a", 3, 0, 3);
    let _r = run_done_with_result(&mut w, "p1.a.2", 3, b"2");
    let _r = run_done_with_result(&mut w, "p1.a.0", 1, b"0");
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Running);
    let _r = run_done_with_result(&mut w, "p1.a.1", 2, b"1");
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Succeeded);
    let ids: Vec<&str> = step.outputs().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, [out(1).id, out(2).id, out(3).id]);
    let results: Vec<&[u8]> = step.run_results.values().map(|b| &b.0[..]).collect();
    assert_eq!(results, [&b"0"[..], b"1", b"2"]);
}

#[test]
fn failures_at_the_allowance_succeed_and_one_over_fails_and_stops_the_step() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = fan_start(&mut w, "a", 4, 1, 4);
    let _r = run_failed(&mut w, "p1.a.1");
    for (i, n) in [(0, 1), (2, 2), (3, 3)] {
        let _r = run_done_with_result(&mut w, &format!("p1.a.{i}"), n, b"1");
    }
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Succeeded, "exactly at the limit");
    assert_eq!(step.failed_items, 1);
    assert_eq!(step.outputs().count(), 3, "only the successful outputs");
    let _s = decide(&mut w, PIPE, "b", StepVerdict::Skipped);
    assert_eq!(
        pipeline(&w, PIPE).state,
        PipelineState::SucceededWithFailures
    );

    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = fan_start(&mut w, "a", 4, 1, 3);
    let _r = run_failed(&mut w, "p1.a.0");
    assert!(!w.record("p1.a.2").cancel_requested, "within the allowance");
    let _r = run_failed(&mut w, "p1.a.1");
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Running, "a run is still going");
    assert!(w.record("p1.a.2").cancel_requested, "one over cancels it");
    assert_eq!(why(&more(&mut w, "a", 3, 4)), STEP_STOPPING);
    let end = leader(&w, "p1.a.2", FinalOutcome::Cancelled);
    let _f = w.finish(end);
    let p = pipeline(&w, PIPE);
    assert_eq!(p.steps["a"].status, StepStatus::Failed);
    assert_eq!(p.steps["a"].reason.as_deref(), Some(TOO_MANY_FAILURES));
    assert_eq!(p.steps["a"].failed_items, 3);
    assert_eq!(p.steps["a"].runs.len(), 3, "no fourth run was created");
    assert_eq!(p.state, PipelineState::Failed);
}

#[test]
fn a_failed_batch_run_fails_all_its_items() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let fan = FanOut {
        total: 3,
        items: 10,
        batch: 4,
        allowed: 2,
    };
    let runs = runs_of(PIPE, "a", 0, 3);
    let _s = decide(
        &mut w,
        PIPE,
        "a",
        StepVerdict::Start {
            runs,
            fan,
            cached: Vec::new(),
        },
    );
    let _r = run_failed(&mut w, "p1.a.2");
    assert_eq!(pipeline(&w, PIPE).steps["a"].failed_items, 2, "4,4,2 items");
    let _r = run_done_with_result(&mut w, "p1.a.0", 1, b"1");
    let _r = run_done_with_result(&mut w, "p1.a.1", 2, b"1");
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Succeeded);
    assert_eq!(
        pipeline(&w, PIPE).state,
        PipelineState::SucceededWithFailures
    );
}

#[test]
fn without_an_allowance_one_failed_item_fails_the_step_with_its_reason() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = fan_start(&mut w, "a", 3, 0, 3);
    let _r = run_failed(&mut w, "p1.a.1");
    assert!(w.record("p1.a.0").cancel_requested);
    assert!(w.record("p1.a.2").cancel_requested);
    for i in [0, 2] {
        let run = format!("p1.a.{i}");
        let end = leader(&w, &run, FinalOutcome::Cancelled);
        let _f = w.finish(end);
    }
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Failed);
    assert_eq!(step.reason.as_deref(), Some("trap"), "the first failure");
}

/// A step stopped past its allowance flags its own runs, read as a range of the `runs`
/// table's `pipeline` index: no record of another step's runs is read, however many there
/// are ([An app group's tables](https://calimero-network.github.io/core/protocol/storage/#an-app-groups-tables)).
#[test]
fn stopping_a_step_reads_none_of_another_steps_runs() {
    let reads = |others: usize| {
        let mut w = World::new();
        let _a = begin(&mut w, PIPE, &["a", "b"]);
        let _s = fan_start(&mut w, "a", 2, 0, 2);
        let _b = fan_start(&mut w, "b", others as u32, 0, others);
        let k = job_key(1);
        let _assigned = w.assign("p1.a.0", &k);
        let end = trapped(&w, "p1.a.0", &k);
        let store = w.r.machine.state.component.tables.store().clone();
        let before = store.reads();
        let _f = w.finish(end);
        let read = store.reads() - before;
        assert!(w.record("p1.a.1").cancel_requested);
        assert!(!w.record("p1.b.0").cancel_requested);
        read
    };
    assert_eq!(reads(24), reads(1));
}

#[test]
fn fail_fast_cancels_the_rest_of_the_run_and_ends_it_failed() {
    let mut w = World::new();
    let mut entry = start_entry(PIPE, &["a", "b", "c"]);
    entry.fail_fast = true;
    let _a = w.push(&ComponentCmd::PipelineStart(Box::new(entry)));
    let _s = start_step(&mut w, PIPE, "a");
    let _s = start_step(&mut w, PIPE, "b");
    let _r = run_failed(&mut w, "p1.a.0");
    let p = pipeline(&w, PIPE);
    assert!(p.stopping && !p.cancel_requested);
    assert_eq!(p.steps["c"].status, StepStatus::Cancelled);
    assert!(w.record("p1.b.0").cancel_requested);
    assert_eq!(p.state, PipelineState::Running, "b has a run going");
    let end = leader(&w, "p1.b.0", FinalOutcome::Cancelled);
    let _f = w.finish(end);
    let p = pipeline(&w, PIPE);
    assert_eq!(p.state, PipelineState::Failed);
    assert_eq!(p.steps["b"].status, StepStatus::Failed);
    assert!(w.active().is_empty());
}

#[test]
fn without_fail_fast_only_dependents_are_upstream_failed() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = start_step(&mut w, PIPE, "a");
    let _s = start_step(&mut w, PIPE, "b");
    let _r = run_failed(&mut w, "p1.a.0");
    assert!(!pipeline(&w, PIPE).stopping);
    assert!(!w.record("p1.b.0").cancel_requested);
}

#[test]
fn a_cancel_between_waves_settles_the_step_that_has_no_run_left() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let _r = run_done_with_result(&mut w, "p1.a.0", 1, b"1");
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Running, "two runs to go");
    let _c = w.push(&ComponentCmd::PipelineCancel(Box::new(
        PipelineCancelEntry {
            run: PIPE.into(),
            ts_ms: 7,
        },
    )));
    let p = pipeline(&w, PIPE);
    assert_eq!(p.steps["a"].status, StepStatus::Failed);
    assert_eq!(p.steps["a"].reason.as_deref(), Some("cancelled"));
    assert_eq!(p.state, PipelineState::Cancelled);
}

#[test]
fn results_past_the_step_bound_are_dropped_and_flagged() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let n = crate::component::MAX_STEP_RESULTS_BYTES / crate::component::MAX_STEP_RESULT_BYTES + 2;
    let _s = fan_start(&mut w, "a", u32::try_from(n).unwrap(), 0, n);
    let big = vec![b'x'; crate::component::MAX_STEP_RESULT_BYTES];
    for i in 0..n {
        let _r = run_done_with_result(
            &mut w,
            &format!("p1.a.{i}"),
            u8::try_from(i + 1).unwrap(),
            &big,
        );
    }
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(
        step.status,
        StepStatus::Succeeded,
        "the step still succeeds"
    );
    assert!(step.results_too_large);
    assert!(step.run_results.is_empty());
    assert_eq!(step.outputs().count(), n);
}

#[test]
fn a_running_fan_out_between_waves_can_be_failed_but_a_started_one_cannot() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let fail = || StepVerdict::Failed {
        reason: "PIPELINE_UNAVAILABLE".into(),
    };
    let _s = start_step(&mut w, PIPE, "b");
    assert_eq!(
        why(&decide(&mut w, PIPE, "b", fail())),
        DECIDED,
        "b has all its runs"
    );
    let a = decide(&mut w, PIPE, "a", fail());
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Failed);
    assert!(w.record("p1.a.0").cancel_requested);
}

fn keyed(pipeline: &str, step: &str, i: usize, key: &str) -> StepRun {
    StepRun {
        cache_key: Some(key.into()),
        ..step_run(pipeline, step, i)
    }
}

fn hit(index: u32, key: &str) -> CachedRun {
    CachedRun {
        index,
        key: key.into(),
    }
}

fn decide_at(w: &mut World, run: &str, step: &str, decision: StepVerdict, ts_ms: u64) -> Applied {
    w.push(&ComponentCmd::PipelineStep(Box::new(StepDecisionEntry {
        run: run.into(),
        step: step.into(),
        decision,
        ts_ms,
    })))
}

fn entry(w: &World, key: &str) -> Option<CacheEntry> {
    w.r.machine.cache_entry(key)
}

/// The cache's keys, oldest first: its age index in order.
fn order(w: &World) -> Vec<String> {
    let cache = w.r.machine.state.component.tables.step_cache();
    cache
        .find("age", &[], None, None)
        .into_iter()
        .map(|(k, _)| k)
        .collect()
}

/// Pipeline `id` runs one keyed step to done at `ts_ms`, leaving a cache entry for output `n`.
fn make_entry(w: &mut World, id: &str, key: &str, n: u8, ts_ms: u64) {
    let _b = begin(w, id, &["a"]);
    let runs = vec![keyed(id, "a", 0, key)];
    let _s = decide(
        w,
        id,
        "a",
        StepVerdict::Start {
            runs,
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    let run = format!("{id}.a.0");
    let k = job_key(1);
    let _a = w.assign(&run, &k);
    let mut done = done_with(w, &run, &k, n);
    done.ts_ms = ts_ms;
    let a = w.finish(done);
    assert!(a.status == Status::Ok && !a.conflict, "{a:?}");
}

fn start_cached(w: &mut World, id: &str, cached: Vec<CachedRun>, ts_ms: u64) -> Applied {
    let _b = begin(w, id, &["a"]);
    let start = StepVerdict::Start {
        runs: Vec::new(),
        fan: FanOut::SINGLE,
        cached,
    };
    decide_at(w, id, "a", start, ts_ms)
}

#[test]
fn a_done_run_with_a_key_writes_an_entry_and_pins_its_outputs() {
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k1", 1, 9);
    let e = entry(&w, "k1").expect("no entry");
    assert_eq!(e.outputs.len(), 1);
    assert_eq!(e.outputs[0].id, out(1).id);
    assert_eq!(e.result, Some(Bytes(b"\"ok\"".to_vec())));
    assert_eq!((e.ts_ms, e.source_run.as_str()), (9, "p1.a.0"));
    assert_eq!(order(&w), vec!["k1".to_owned()]);
    assert_eq!(refs(&w, 1), 2, "the pipeline run and the entry");
}

/// [`make_entry`] whose run read files that came from app `a`, and whose egress was `closed`.
fn make_tainted_entry(w: &mut World, key: &str, closed: bool) {
    let _b = begin(w, PIPE, &["a"]);
    let runs = vec![keyed(PIPE, "a", 0, key)];
    let fan = FanOut::SINGLE;
    let start = StepVerdict::Start {
        runs,
        fan,
        cached: Vec::new(),
    };
    let _s = decide(w, PIPE, "a", start);
    let k = job_key(1);
    let _a = w.assign("p1.a.0", &k);
    let mut done = done_with(w, "p1.a.0", &k, 1);
    done.origins = RunOrigins {
        sources: vec!["a".to_owned()],
        closed,
    };
    let a = w.finish(done);
    assert!(a.status == Status::Ok && !a.conflict, "{a:?}");
}

#[test]
fn a_step_run_that_read_received_files_is_not_cached_and_a_closed_one_delivers_no_result() {
    for (closed, delivered) in [(false, 1), (true, 0)] {
        let mut w = World::new();
        make_tainted_entry(&mut w, "k1", closed);
        assert!(
            entry(&w, "k1").is_none(),
            "closed {closed}: a cached result outlives the switch"
        );
        let step = &pipeline(&w, PIPE).steps["a"];
        assert_eq!(step.status, StepStatus::Succeeded, "closed {closed}");
        assert_eq!(step.outputs().count(), 1, "the output is still the step's");
        assert_eq!(step.run_results.len(), delivered, "closed {closed}");
    }
}

#[test]
fn a_failed_run_or_a_run_without_a_key_writes_no_entry() {
    let mut w = World::new();
    let _b = begin(&mut w, PIPE, &["a", "b"]);
    let runs = vec![keyed(PIPE, "a", 0, "k1")];
    let _s = decide(
        &mut w,
        PIPE,
        "a",
        StepVerdict::Start {
            runs,
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    let k = job_key(1);
    let _a = w.assign("p1.a.0", &k);
    let failed = trapped(&w, "p1.a.0", &k);
    let _f = w.finish(failed);
    assert!(entry(&w, "k1").is_none(), "a failed run");
    let _s = start_step(&mut w, PIPE, "b");
    let _r = run_done(&mut w, "p1.b.0", 2);
    assert!(order(&w).is_empty(), "a run with no key");
    assert_eq!(refs(&w, 2), 1);
}

#[test]
fn a_cached_decision_settles_the_step_with_no_run_record() {
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k1", 1, 9);
    let a = start_cached(&mut w, "p2", vec![hit(0, "k1")], 20);
    assert!(a.status == Status::Ok, "{a:?}");
    let step = &pipeline(&w, "p2").steps["a"];
    assert_eq!(step.status, StepStatus::Succeeded);
    assert!(step.is_cached());
    assert_eq!(step.outputs().next().unwrap().id, out(1).id);
    assert_eq!(step.result(), Some(&Bytes(b"\"ok\"".to_vec())));
    assert_eq!(step.finished, 1);
    assert!(w.r.machine.run_record("p2.a.0").is_none());
    assert_eq!(refs(&w, 1), 3, "the first run, the entry and this run");
    assert_eq!(
        entry(&w, "k1").unwrap().ts_ms,
        20,
        "a hit refreshes the entry"
    );
    assert_eq!(pipeline(&w, "p2").state, PipelineState::Succeeded);
}

#[test]
fn a_fan_out_takes_its_cached_items_in_item_order() {
    let mut w = World::new();
    make_entry(&mut w, "p1", "k0", 1, 9);
    make_entry(&mut w, "q1", "k2", 2, 9);
    let _b = begin(&mut w, "p2", &["a"]);
    let fan = FanOut {
        total: 3,
        items: 3,
        batch: 1,
        allowed: 0,
    };
    let start = StepVerdict::Start {
        runs: vec![step_run("p2", "a", 1)],
        fan,
        cached: vec![hit(0, "k0"), hit(2, "k2")],
    };
    let a = decide(&mut w, "p2", "a", start);
    assert!(a.status == Status::Ok, "{a:?}");
    let step = &pipeline(&w, "p2").steps["a"];
    assert_eq!(step.status, StepStatus::Running);
    assert_eq!(step.runs.len(), 3);
    assert_eq!(step.finished, 2);
    assert_eq!(w.record("p2.a.1").pipeline.unwrap().index, 1);
    let _r = run_done(&mut w, "p2.a.1", 3);
    let step = &pipeline(&w, "p2").steps["a"];
    assert_eq!(step.status, StepStatus::Succeeded);
    assert!(!step.is_cached());
    assert_eq!(step.cached_items, 2);
    let ids: Vec<String> = step.outputs().map(|o| o.id.clone()).collect();
    assert_eq!(ids, vec![out(1).id, out(3).id, out(2).id]);
}

#[test]
fn a_cached_decision_whose_entry_is_gone_is_refused_from_that_index() {
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k0", 1, 9);
    let _b = begin(&mut w, "p2", &["a"]);
    let fan = FanOut {
        total: 2,
        items: 2,
        batch: 1,
        allowed: 0,
    };
    let none = StepVerdict::Start {
        runs: Vec::new(),
        fan,
        cached: vec![hit(0, "missing"), hit(1, "k0")],
    };
    assert_eq!(why(&decide(&mut w, "p2", "a", none)), CACHE_GONE);
    assert_eq!(status(&w, "p2", "a"), StepStatus::Pending);
    let part = StepVerdict::Start {
        runs: Vec::new(),
        fan,
        cached: vec![hit(0, "k0"), hit(1, "missing")],
    };
    let a = decide(&mut w, "p2", "a", part);
    assert!(a.status == Status::Ok, "{a:?}");
    let step = &pipeline(&w, "p2").steps["a"];
    assert_eq!(
        (step.status, step.runs.len(), step.finished),
        (StepStatus::Running, 1, 1)
    );
}

#[test]
fn a_decision_that_does_not_tile_its_indices_fails_the_step() {
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k0", 1, 9);
    let fan = FanOut {
        total: 2,
        items: 2,
        batch: 1,
        allowed: 0,
    };
    for (id, cached) in [
        ("p2", vec![hit(0, "k0"), hit(0, "k0")]),
        ("p3", vec![hit(5, "k0")]),
    ] {
        let _b = begin(&mut w, id, &["a"]);
        let start = StepVerdict::Start {
            runs: Vec::new(),
            fan,
            cached,
        };
        let a = decide(&mut w, id, "a", start);
        assert_eq!(status(&w, id, "a"), StepStatus::Failed, "{a:?}");
        assert_eq!(
            pipeline(&w, id).steps["a"].reason.as_deref(),
            Some("BAD_START")
        );
    }
}

#[test]
fn past_the_entry_limit_the_oldest_goes_and_releases_its_holds() {
    let mut w = World::new();
    for i in 0..=MAX_CACHE_ENTRIES {
        let n = u8::try_from(i + 1).unwrap();
        make_entry(&mut w, &format!("e{i}"), &format!("k{i}"), n, 9);
    }
    assert!(entry(&w, "k0").is_none());
    assert_eq!(order(&w).len(), MAX_CACHE_ENTRIES);
    assert_eq!(
        refs(&w, 1),
        1,
        "only the pipeline run holds the evicted one"
    );
    assert_eq!(refs(&w, 2), 2);
}

fn aged_world() -> World {
    let mut w = World::new();
    for (i, ts) in [(0u8, 100u64), (1, 100), (2, 100), (3, 200)] {
        make_entry(&mut w, &format!("e{i}"), &format!("k{i}"), i + 1, ts);
    }
    w
}

#[test]
fn entries_expire_by_entry_timestamps_a_few_per_entry() {
    let mut w = aged_world();
    let late = 100 + CACHE_TTL_MS;
    let _b = begin(&mut w, "z", &["a"]);
    let _d = decide_at(&mut w, "z", "a", StepVerdict::Skipped, late);
    assert_eq!(
        order(&w),
        vec!["k2".to_owned(), "k3".to_owned()],
        "two dropped at most"
    );
    assert!(entry(&w, "k0").is_none() && entry(&w, "k1").is_none());
    assert_eq!(refs(&w, 1), 1, "the dropped entry released its hold");
    let _b = begin(&mut w, "y", &["a"]);
    let _d = decide_at(&mut w, "y", "a", StepVerdict::Skipped, late);
    assert_eq!(
        order(&w),
        vec!["k3".to_owned()],
        "k3 is younger than the limit"
    );
}

#[test]
fn two_replicas_fed_the_same_entries_expire_the_same_entries() {
    let run = || {
        let mut w = aged_world();
        let _b = begin(&mut w, "z", &["a"]);
        let _d = decide_at(&mut w, "z", "a", StepVerdict::Skipped, 100 + CACHE_TTL_MS);
        w
    };
    let (a, b) = (run(), run());
    assert_eq!(order(&a), order(&b));
    for n in 1..=4 {
        assert_eq!(refs(&a, n), refs(&b, n));
    }
    assert_eq!(
        a.r.machine.state.component.head,
        b.r.machine.state.component.head
    );
}

/// A table whose run at `step_run`'s caps costs 55 at worst: 5 vCPU-seconds at 10 and 1 GiB-second at 5.
const TABLE: calimero_pipeline::PriceTable = calimero_pipeline::PriceTable {
    version: 1,
    fuel_per_vcpu_second: 1,
    vcpu_second: 10,
    gib_second: 5,
    connector_gib: 0,
    storage_gib_month: 0,
    egress_gib: 0,
};
const UNIT: u64 = 55;

fn begin_capped(w: &mut World, id: &str, max_cost: u64) -> Applied {
    let entry = PipelineStartEntry {
        cost: Some(CostCap {
            max_cost,
            price_version: 1,
            table: TABLE,
            worst_case: 0,
        }),
        ..start_entry(id, &["a"])
    };
    w.push(&ComponentCmd::PipelineStart(Box::new(entry)))
}

/// A done final of `run` that burned `fuel`.
fn run_done_burning(w: &mut World, run: &str, n: u8, fuel: u64) -> Applied {
    let k = job_key(1);
    let _a = w.assign(run, &k);
    let mut entry = done_with(w, run, &k, n);
    entry.usage.fuel = fuel;
    if let Some(rep) = entry.report.as_mut() {
        rep.usage.fuel = fuel;
        entry.signature = Some(sign_report(&k, &DIGEST, rep).unwrap());
    }
    w.finish(entry)
}

#[test]
fn a_start_that_would_cross_the_cost_cap_is_refused_and_changes_nothing() {
    let mut w = World::new();
    let _b = begin_capped(&mut w, PIPE, 2 * UNIT - 1);
    let a = fan_start(&mut w, "a", 3, 0, 2);
    assert_eq!(why(&a), COST_CAP);
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Pending);
    assert!(w.r.machine.run_record("p1.a.0").is_none());
    let a = fan_start(&mut w, "a", 3, 0, 1);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(pipeline(&w, PIPE).committed_cost(), u128::from(UNIT));
    assert_eq!(why(&more(&mut w, "a", 1, 2)), COST_CAP);
    assert_eq!(pipeline(&w, PIPE).steps["a"].runs.len(), 1);
    assert!(w.r.machine.run_record("p1.a.1").is_none());
}

#[test]
fn a_cost_cap_counts_what_finished_runs_used_not_their_worst_case() {
    let mut w = World::new();
    let _b = begin_capped(&mut w, PIPE, 2 * UNIT);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let _r = run_done_burning(&mut w, "p1.a.0", 1, 1);
    let p = pipeline(&w, PIPE);
    // 1 vCPU-second at 10 and 1 GiB-second at 5
    assert_eq!((p.cost_so_far, p.steps["a"].cost), (15, 15));
    assert_eq!(p.committed_cost(), 15);
    let a = more(&mut w, "a", 1, 3);
    assert_eq!(why(&a), COST_CAP, "15 and two worst cases pass the cap");
    let a = more(&mut w, "a", 1, 2);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(pipeline(&w, PIPE).committed_cost(), u128::from(15 + UNIT));
}

#[test]
fn a_run_answered_from_the_cache_costs_nothing() {
    let mut w = World::new();
    make_entry(&mut w, "e", "k1", 1, 9);
    let _b = begin_capped(&mut w, PIPE, UNIT);
    let fan = FanOut {
        total: 2,
        items: 2,
        batch: 1,
        allowed: 0,
    };
    let start = StepVerdict::Start {
        runs: vec![step_run(PIPE, "a", 0)],
        fan,
        cached: vec![hit(1, "k1")],
    };
    let a = decide(&mut w, PIPE, "a", start);
    assert!(a.status == Status::Ok, "{a:?}");
    let p = pipeline(&w, PIPE);
    assert_eq!((p.cost_so_far, p.committed_cost()), (0, u128::from(UNIT)));
}

#[test]
fn a_capped_step_lets_its_active_runs_finish_then_fails_with_the_cap() {
    let mut w = World::new();
    let _b = begin_capped(&mut w, PIPE, UNIT);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let capped = StepVerdict::Failed {
        reason: COST_CAP.into(),
    };
    let a = decide(&mut w, PIPE, "a", capped.clone());
    assert!(a.status == Status::Ok, "{a:?}");
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Running, "the active run goes on");
    assert!(step.capped && !w.record("p1.a.0").cancel_requested);
    assert_eq!(why(&more(&mut w, "a", 1, 2)), COST_CAP);
    let again = decide(&mut w, PIPE, "a", capped);
    assert!(again.status == Status::Ok, "a repeated cap is the same cap");
    let _r = run_done_burning(&mut w, "p1.a.0", 1, 5);
    let p = pipeline(&w, PIPE);
    assert_eq!(p.steps["a"].status, StepStatus::Failed);
    assert_eq!(p.steps["a"].reason.as_deref(), Some(COST_CAP));
    assert_eq!(p.state, PipelineState::Failed);
    assert!(p.cost_so_far <= UNIT);
}

const WALL_MS: u64 = 7_000; // what `step_run`'s caps hold: 7 seconds

fn begin_budgeted(w: &mut World, id: &str, fuel: u64, wall_ms: u64) -> Applied {
    let entry = PipelineStartEntry {
        usage: Some(UsageCap {
            max_usage: Units { fuel, wall_ms },
            worst_case: Units::default(),
        }),
        ..start_entry(id, &["a"])
    };
    w.push(&ComponentCmd::PipelineStart(Box::new(entry)))
}

/// A run of `step` that was granted `fuel` and `wall_secs`, less than its method's caps.
fn granted(step: &str, i: usize, fuel: u64, wall_secs: u32) -> StepRun {
    let mut run = step_run(PIPE, step, i);
    run.caps.fuel = fuel;
    run.caps.wall_secs = wall_secs;
    run
}

fn more_with(w: &mut World, step: &str, runs: Vec<StepRun>) -> Applied {
    let more = StepVerdict::More {
        runs,
        cached: Vec::new(),
    };
    decide(w, PIPE, step, more)
}

const GRANT_MS: u64 = 6; // when `decide` logs a step's runs, so when their grants start

/// A done final of `run`, `ran_ms` after its grant, that used `fuel` and no CPU time: a job that
/// mostly waited.
fn run_done_using(w: &mut World, run: &str, n: u8, fuel: u64, ran_ms: u64) -> Applied {
    let k = job_key(1);
    let _a = w.assign(run, &k);
    done_after(w, run, n, fuel, ran_ms)
}

/// [`run_done_using`] for a run whose attempts are already assigned.
fn done_after(w: &mut World, run: &str, n: u8, fuel: u64, ran_ms: u64) -> Applied {
    let k = job_key(1);
    let mut entry = done_with(w, run, &k, n);
    entry.ts_ms = GRANT_MS + ran_ms;
    entry.usage.fuel = fuel;
    entry.usage.cpu_micros = 0;
    if let Some(rep) = entry.report.as_mut() {
        rep.usage.fuel = fuel;
        rep.usage.cpu_micros = 0;
        entry.signature = Some(sign_report(&k, &DIGEST, rep).unwrap());
    }
    w.finish(entry)
}

fn units(p: &PipelineRun) -> (Units, Units) {
    (p.usage_so_far, p.usage_held)
}

#[test]
fn a_start_granting_more_than_the_budget_has_left_is_refused_and_changes_nothing() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 9, 100_000);
    let a = fan_start(&mut w, "a", 3, 0, 2);
    assert_eq!(why(&a), BUDGET_EXHAUSTED, "two grants of 5 pass 9");
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Pending);
    assert!(w.r.machine.run_record("p1.a.0").is_none());
    let a = fan_start(&mut w, "a", 3, 0, 1);
    assert!(a.status == Status::Ok, "{a:?}");
    let held = Units {
        fuel: 5,
        wall_ms: WALL_MS,
    };
    assert_eq!(units(&pipeline(&w, PIPE)), (Units::default(), held));
    assert_eq!(
        why(&more(&mut w, "a", 1, 2)),
        BUDGET_EXHAUSTED,
        "4 fuel left"
    );
    assert!(w.r.machine.run_record("p1.a.1").is_none());
}

#[test]
fn a_job_granted_what_is_left_may_start_and_one_granted_nothing_may_not() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 7, 100_000);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    assert_eq!(
        why(&more_with(&mut w, "a", vec![granted("a", 1, 3, 7)])),
        BUDGET_EXHAUSTED
    );
    let a = more_with(&mut w, "a", vec![granted("a", 1, 2, 7)]);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(pipeline(&w, PIPE).usage_held.fuel, 7);
    for (fuel, secs) in [(0, 1), (1, 0)] {
        let zero = more_with(&mut w, "a", vec![granted("a", 2, fuel, secs)]);
        assert_eq!(why(&zero), BUDGET_EXHAUSTED, "{fuel} fuel, {secs} s");
    }
}

#[test]
fn a_job_that_ends_gives_back_what_it_did_not_use() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 10, 14_000);
    let _s = fan_start(&mut w, "a", 4, 0, 2);
    assert_eq!(
        why(&more(&mut w, "a", 2, 3)),
        BUDGET_EXHAUSTED,
        "all of it is held"
    );
    // 1 fuel, and 2.5 s between its grant and its end
    let _r = run_done_using(&mut w, "p1.a.0", 1, 1, 2_500);
    let p = pipeline(&w, PIPE);
    let used = Units {
        fuel: 1,
        wall_ms: 2_500,
    };
    let held = Units {
        fuel: 5,
        wall_ms: WALL_MS,
    };
    assert_eq!(units(&p), (used, held));
    // 4 fuel and 4500 ms are left now
    assert_eq!(
        pipeline(&w, PIPE).usage_left(),
        Some(Units {
            fuel: 4,
            wall_ms: 4_500
        })
    );
    let a = more_with(&mut w, "a", vec![granted("a", 2, 4, 4)]);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(
        pipeline(&w, PIPE).usage_left(),
        Some(Units {
            fuel: 0,
            wall_ms: 500
        })
    );
}

#[test]
fn a_job_is_charged_the_wall_time_between_its_grant_and_its_end_not_its_cpu_time() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 100, 100_000);
    let _s = fan_start(&mut w, "a", 2, 0, 2);
    // It reported no CPU time at all: it waited 5 s of the 7 it was granted.
    let _r = run_done_using(&mut w, "p1.a.0", 1, 1, 5_000);
    let waited = Units {
        fuel: 1,
        wall_ms: 5_000,
    };
    assert_eq!(pipeline(&w, PIPE).usage_so_far, waited);
    // One that waited past its grant is charged the grant.
    let _r = run_done_using(&mut w, "p1.a.1", 2, 1, 9_000);
    let cut = Units {
        fuel: 2,
        wall_ms: 5_000 + WALL_MS,
    };
    assert_eq!(pipeline(&w, PIPE).usage_so_far, cut);
}

#[test]
fn a_job_whose_final_carries_no_report_is_charged_every_grant_it_held() {
    // A timeout by the deadline, the quota and a final too large end a run after one attempt;
    // a run is lost once every attempt is used. None left a report, so each attempt may have
    // run on its job node to its caps: its whole grant of fuel and wall time.
    for (reason, attempts) in [
        (FailedReason::Timeout, 1),
        (FailedReason::Quota, 1),
        (FailedReason::TooLarge, 1),
        (FailedReason::Lost, MAX_ATTEMPTS),
    ] {
        let mut w = World::new();
        let _b = begin_budgeted(&mut w, PIPE, 100, 100_000);
        let _s = fan_start(&mut w, "a", 1, 0, 1);
        for _ in 0..attempts {
            assert!(w.assign("p1.a.0", &job_key(1)).status == Status::Ok);
        }
        let mut end = leader(&w, "p1.a.0", FinalOutcome::Failed { reason });
        end.ts_ms = GRANT_MS + 3_000;
        let _f = w.finish(end);
        // Each attempt's grant, though the record puts 3 s between the grant and the end.
        let charged = Units {
            fuel: 5 * u64::from(attempts),
            wall_ms: WALL_MS * u64::from(attempts),
        };
        assert_eq!(
            units(&pipeline(&w, PIPE)),
            (charged, Units::default()),
            "{reason:?}"
        );
    }
}

#[test]
fn a_wall_capped_timeout_is_charged_the_fuel_its_job_signed_and_its_proof_states_it() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 100, 100_000);
    let _s = fan_start(&mut w, "a", 1, 0, 1);
    let k = job_key(1);
    assert!(w.assign("p1.a.0", &k).status == Status::Ok);
    let mut end = signed_timeout(&w, "p1.a.0", &k);
    let rep = end.report.as_mut().unwrap();
    rep.usage.fuel = 3;
    end.signature = Some(sign_report(&k, &DIGEST, rep).unwrap());
    end.usage.fuel = 3;
    end.ts_ms = GRANT_MS + 3_000;
    let _f = w.finish(end);
    // What it signed, and the wall time between its grant and its end.
    let charged = Units {
        fuel: 3,
        wall_ms: 3_000,
    };
    assert_eq!(units(&pipeline(&w, PIPE)), (charged, Units::default()));
    let p = proof_of(&w, "p1.a.0");
    assert_eq!(p.outcome, "failed:timeout");
    assert_eq!(p.usage.fuel, "3", "the usage the counters charge");
    assert!(p.signature.is_some() && p.report_sha256.is_some());
    assert!(w.r.machine.job_evidence("p1.a.0").is_some());
}

#[test]
fn a_job_its_cancel_stopped_is_charged_the_fuel_it_signed() {
    // The engine counts a run its cancel stopped as having used its whole fuel budget, so the
    // job node's `cancelled` report signs the grant.
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 100, 100_000);
    let _s = fan_start(&mut w, "a", 1, 0, 1);
    let k = job_key(1);
    assert!(w.assign("p1.a.0", &k).status == Status::Ok);
    let _c = w.push(&ComponentCmd::PipelineCancel(Box::new(
        PipelineCancelEntry {
            run: PIPE.into(),
            ts_ms: 7,
        },
    )));
    let mut end = leader(
        &w,
        "p1.a.0",
        FinalOutcome::Failed {
            reason: FailedReason::Cancelled,
        },
    );
    let rep = report(
        "p1.a.0",
        1,
        ReportStatus::Failed,
        Some(FailReason::Cancelled),
        &[],
    );
    end.usage = rep.usage;
    end.signature = Some(sign_report(&k, &DIGEST, &rep).unwrap());
    end.report = Some(rep);
    end.ts_ms = GRANT_MS + 1_000;
    let f = w.finish(end);
    assert!(f.status == Status::Ok, "{f:?}");
    let charged = Units {
        fuel: 5,
        wall_ms: 1_000,
    };
    assert_eq!(units(&pipeline(&w, PIPE)), (charged, Units::default()));
}

#[test]
fn every_attempt_of_a_job_is_charged_and_holds_its_own_grant() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 15, 100_000);
    let _s = fan_start(&mut w, "a", 1, 0, 1);
    let k = job_key(1);
    let grant = Units {
        fuel: 5,
        wall_ms: WALL_MS,
    };
    assert!(w.assign("p1.a.0", &k).status == Status::Ok);
    assert_eq!(pipeline(&w, PIPE).usage_held, grant, "the first attempt");
    // Two attempts are lost, each having run to its end; the third is done.
    assert!(w.assign("p1.a.0", &k).status == Status::Ok);
    assert!(w.assign("p1.a.0", &k).status == Status::Ok);
    let held = Units {
        fuel: 15,
        wall_ms: 3 * WALL_MS,
    };
    assert_eq!(
        pipeline(&w, PIPE).usage_held,
        held,
        "each attempt holds one"
    );
    let _r = done_after(&mut w, "p1.a.0", 1, 2, 3_000);
    let p = pipeline(&w, PIPE);
    // Two whole grants for the lost attempts, whose job nodes may have run on to their caps
    // after the leader gave them up, and what the third used: its fuel, and its own wall time
    // from its assignment at 103 ms to its end.
    let charged = Units {
        fuel: 5 + 5 + 2,
        wall_ms: WALL_MS + WALL_MS + (GRANT_MS + 3_000 - 103),
    };
    assert_eq!(units(&p), (charged, Units::default()));
    assert!(charged.fuel <= 15);
}

#[test]
fn a_retry_the_budget_cannot_hold_is_refused_and_the_attempt_is_not_recorded() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 9, 100_000);
    let _s = fan_start(&mut w, "a", 1, 0, 1);
    let k = job_key(1);
    assert!(w.assign("p1.a.0", &k).status == Status::Ok);
    assert_eq!(
        why(&w.assign("p1.a.0", &k)),
        BUDGET_EXHAUSTED,
        "4 fuel left"
    );
    assert_eq!(w.record("p1.a.0").attempts.len(), 1);
    assert_eq!(pipeline(&w, PIPE).usage_held.fuel, 5);
}

#[test]
fn another_attempt_of_a_job_is_affordable_only_while_its_runs_budget_holds_its_grant() {
    for (fuel, affords) in [(9, false), (10, true)] {
        let mut w = World::new();
        let _b = begin_budgeted(&mut w, PIPE, fuel, 100_000);
        let _s = fan_start(&mut w, "a", 1, 0, 1);
        assert!(w.assign("p1.a.0", &job_key(1)).status == Status::Ok);
        let rec = w.record("p1.a.0");
        assert_eq!(w.r.machine.affords_attempt(&rec), affords, "{fuel}");
    }
}

#[test]
fn a_run_that_fails_while_jobs_run_frees_what_they_hold_and_their_late_ends_still_count() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 100, 100_000);
    let _s = fan_start(&mut w, "a", 3, 0, 2);
    let k = job_key(1);
    for run in ["p1.a.0", "p1.a.1"] {
        assert!(w.assign(run, &k).status == Status::Ok);
    }
    assert_eq!(pipeline(&w, PIPE).usage_held.fuel, 10);
    let failed = StepVerdict::Failed {
        reason: "BAD".into(),
    };
    let a = decide(&mut w, PIPE, "a", failed);
    assert!(a.status == Status::Ok, "{a:?}");
    let p = pipeline(&w, PIPE);
    assert_eq!(p.state, PipelineState::Failed);
    assert_eq!(
        p.usage_held,
        Units::default(),
        "the run is over: nothing is held"
    );
    let _r = done_after(&mut w, "p1.a.0", 1, 3, 1_000);
    let p = pipeline(&w, PIPE);
    let charged = Units {
        fuel: 3,
        wall_ms: 1_000,
    };
    assert_eq!(units(&p), (charged, Units::default()));
}

#[test]
fn a_cancelled_run_frees_what_its_jobs_hold_once_they_end() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 100, 100_000);
    let _s = fan_start(&mut w, "a", 3, 0, 2);
    let k = job_key(1);
    for run in ["p1.a.0", "p1.a.1"] {
        assert!(w.assign(run, &k).status == Status::Ok);
    }
    let cancel = ComponentCmd::PipelineCancel(Box::new(PipelineCancelEntry {
        run: PIPE.into(),
        ts_ms: 7,
    }));
    let a = w.push(&cancel);
    assert!(a.status == Status::Ok, "{a:?}");
    for run in ["p1.a.0", "p1.a.1"] {
        let end = leader(&w, run, FinalOutcome::Cancelled);
        let _f = w.finish(end);
    }
    let p = pipeline(&w, PIPE);
    assert_eq!(p.state, PipelineState::Cancelled);
    assert_eq!(p.usage_held, Units::default());
    assert_eq!(
        p.usage_so_far,
        Units {
            fuel: 10,
            wall_ms: 2 * WALL_MS
        },
        "a stopped job left no report: its grant"
    );
}

#[test]
fn parallel_jobs_hold_and_release_their_own_grants() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 20, 100_000);
    let _s = fan_start(&mut w, "a", 4, 0, 3);
    assert_eq!(pipeline(&w, PIPE).usage_held.fuel, 15);
    // they end out of order, each giving back its own grant
    let _r = run_done_using(&mut w, "p1.a.2", 3, 2, 1_000);
    assert_eq!(pipeline(&w, PIPE).usage_held.fuel, 10);
    let _r = run_done_using(&mut w, "p1.a.0", 1, 5, 7_000);
    let _r = run_done_using(&mut w, "p1.a.1", 2, 1, 0);
    let p = pipeline(&w, PIPE);
    assert_eq!(
        units(&p),
        (
            Units {
                fuel: 8,
                wall_ms: 8_000
            },
            Units::default()
        )
    );
    assert_eq!(
        p.usage_left(),
        Some(Units {
            fuel: 12,
            wall_ms: 92_000
        })
    );
}

#[test]
fn a_budgeted_step_lets_its_active_runs_finish_then_fails_with_the_budget() {
    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 5, 100_000);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let spent = StepVerdict::Failed {
        reason: BUDGET_EXHAUSTED.into(),
    };
    let a = decide(&mut w, PIPE, "a", spent);
    assert!(a.status == Status::Ok, "{a:?}");
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Running, "the active run goes on");
    assert!(step.capped && !w.record("p1.a.0").cancel_requested);
    assert_eq!(why(&more(&mut w, "a", 1, 2)), BUDGET_EXHAUSTED);
    let _r = run_done_using(&mut w, "p1.a.0", 1, 5, 1_000);
    let p = pipeline(&w, PIPE);
    assert_eq!(p.steps["a"].status, StepStatus::Failed);
    assert_eq!(p.steps["a"].reason.as_deref(), Some(BUDGET_EXHAUSTED));
    assert_eq!(p.state, PipelineState::Failed);
}

#[test]
fn a_wave_cut_short_by_a_missing_cache_entry_holds_only_the_runs_it_started() {
    let mut w = World::new();
    make_entry(&mut w, "e", "k0", 1, 9);
    let _b = begin_budgeted(&mut w, PIPE, 20, 100_000);
    let fan = FanOut {
        total: 3,
        items: 3,
        batch: 1,
        allowed: 0,
    };
    // Index 1's entry is gone, so the wave ends there and the run at index 2 never starts.
    let start = StepVerdict::Start {
        runs: vec![step_run(PIPE, "a", 2)],
        fan,
        cached: vec![hit(0, "k0"), hit(1, "missing")],
    };
    let a = decide(&mut w, PIPE, "a", start);
    assert!(a.status == Status::Ok, "{a:?}");
    let p = pipeline(&w, PIPE);
    assert_eq!(p.steps["a"].started, 1);
    assert!(w.r.machine.run_record("p1.a.2").is_none());
    assert_eq!(
        p.usage_held,
        Units::default(),
        "nothing started, nothing held"
    );
    // All the budget is there for the rest of the fan-out.
    let rest = more_with(&mut w, "a", vec![granted("a", 1, 20, 7)]);
    assert!(rest.status == Status::Ok, "{rest:?}");
    assert_eq!(pipeline(&w, PIPE).usage_held.fuel, 20);
}

#[test]
fn a_run_answered_from_the_cache_holds_no_budget() {
    let mut w = World::new();
    make_entry(&mut w, "e", "k1", 1, 9);
    let _b = begin_budgeted(&mut w, PIPE, 5, 100_000);
    let fan = FanOut {
        total: 2,
        items: 2,
        batch: 1,
        allowed: 0,
    };
    let start = StepVerdict::Start {
        runs: vec![step_run(PIPE, "a", 0)],
        fan,
        cached: vec![hit(1, "k1")],
    };
    let a = decide(&mut w, PIPE, "a", start);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(pipeline(&w, PIPE).usage_held.fuel, 5);
}

#[test]
fn a_record_from_before_usage_budgets_still_loads_and_a_new_one_round_trips() {
    let mut w = World::new();
    let _b = begin_capped(&mut w, PIPE, 2 * UNIT);
    let old = serde_json::to_value(pipeline(&w, PIPE)).unwrap();
    for key in ["usage", "usageSoFar", "usageHeld"] {
        assert!(
            old.get(key).is_none(),
            "an old-shaped record writes no {key}"
        );
    }
    assert_eq!(old["cost"]["maxCost"], 2 * UNIT);
    let read: PipelineRun = serde_json::from_value(old).unwrap();
    assert!(read.usage.is_none() && read.cost.is_some());
    assert_eq!(read.usage_left(), None);
    assert!(
        !read.over_usage(&[granted("a", 0, 1_000_000, 1)]),
        "no budget, no refusal"
    );

    let mut w = World::new();
    let _b = begin_budgeted(&mut w, PIPE, 9, 100_000);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let new = pipeline(&w, PIPE);
    let back: PipelineRun = serde_json::from_value(serde_json::to_value(&new).unwrap()).unwrap();
    assert_eq!(back, new);
    assert!(new.cost.is_none() && new.usage.is_some());
}

#[test]
fn a_start_entry_of_the_earlier_shape_decodes_without_a_budget() {
    let old = serde_json::to_value(start_entry(PIPE, &["a"])).unwrap();
    assert!(old.get("usage").is_none());
    let read: PipelineStartEntry = serde_json::from_value(old).unwrap();
    assert!(read.usage.is_none());
}

#[test]
fn a_retry_records_what_it_repeats_and_the_limits_it_raised() {
    let mut w = World::new();
    let limits = BTreeMap::from([(
        "a".to_owned(),
        calimero_pipeline::Limits {
            fuel: Some(9),
            ..Default::default()
        },
    )]);
    let entry = PipelineStartEntry {
        retry_of: Some("old".into()),
        limits: limits.clone(),
        ..start_entry(PIPE, &["a"])
    };
    let a = w.push(&ComponentCmd::PipelineStart(Box::new(entry.clone())));
    assert!(a.status == Status::Ok, "{a:?}");
    let p = pipeline(&w, PIPE);
    assert_eq!((p.retry_of.as_deref(), &p.limits), (Some("old"), &limits));
    let again = w.push(&ComponentCmd::PipelineStart(Box::new(entry)));
    assert!(
        again.status == Status::Ok,
        "the same start repeated is the same run"
    );
    let other = PipelineStartEntry {
        retry_of: Some("newer".into()),
        ..start_entry(PIPE, &["a"])
    };
    let a = w.push(&ComponentCmd::PipelineStart(Box::new(other)));
    assert_eq!(why(&a), KNOWN, "another retry of it is not the same run");
}

#[test]
fn limits_for_a_step_the_run_lacks_are_refused() {
    let mut w = World::new();
    let entry = PipelineStartEntry {
        limits: BTreeMap::from([("ghost".to_owned(), calimero_pipeline::Limits::default())]),
        ..start_entry(PIPE, &["a"])
    };
    let a = w.push(&ComponentCmd::PipelineStart(Box::new(entry)));
    assert_eq!(why(&a), BAD_START);
    assert!(w.r.machine.pipeline_run(PIPE).is_none());
}

#[test]
fn a_run_without_a_cost_cap_records_no_cost() {
    let mut w = World::new();
    let _b = begin(&mut w, PIPE, &["a"]);
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    let p = pipeline(&w, PIPE);
    assert!(p.cost.is_none() && p.cost_so_far == 0 && p.steps["a"].cost == 0);
}

#[test]
fn a_step_runs_in_a_module_the_run_pinned_and_in_no_other() {
    let mut w = World::new();
    let mut entry = start_entry(PIPE, &["a", "b"]);
    entry.modules = BTreeMap::from([("pdf@1".to_owned(), "module-v1".to_owned())]);
    let _a = w.push(&ComponentCmd::PipelineStart(Box::new(entry)));

    let mut pinned = step_run(PIPE, "a", 0);
    pinned.compute_bundle = Some("module-v1".into());
    let _d = decide(
        &mut w,
        PIPE,
        "a",
        StepVerdict::Start {
            runs: vec![pinned],
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    assert_eq!(
        w.record("p1.a.0").compute_bundle.as_deref(),
        Some("module-v1")
    );

    let mut other = step_run(PIPE, "b", 0);
    other.compute_bundle = Some("module-v2".into());
    let _d = decide(
        &mut w,
        PIPE,
        "b",
        StepVerdict::Start {
            runs: vec![other],
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    assert_eq!(status(&w, PIPE, "b"), StepStatus::Failed);
    assert_eq!(
        pipeline(&w, PIPE).steps["b"].reason.as_deref(),
        Some("UNKNOWN_MODULE")
    );
    assert!(w.r.machine.run_record("p1.b.0").is_none());
}

fn proof_of(w: &World, run: &str) -> calimero_client::receipt::StepRunProof {
    w.r.machine.step_proof(run).expect("no proof")
}

#[test]
fn a_linked_done_final_writes_a_proof_with_the_attempts_key_and_digest() {
    let mut w = World::new();
    let _b = begin(&mut w, PIPE, &["a"]);
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    let p = proof_of(&w, "p1.a.0");
    let k = job_key(1);
    assert_eq!((p.step.as_str(), p.index, p.attempt), ("a", 0, 1));
    assert_eq!(p.outcome, "done");
    assert_eq!(
        p.job_key.as_deref(),
        Some(hex::encode(k.verifying_key().to_bytes()).as_str())
    );
    assert_eq!(
        p.assignment_digest.as_deref(),
        Some(hex::encode(DIGEST).as_str())
    );
    let rep = report("p1.a.0", 1, ReportStatus::Done, None, &[out(1)]);
    let message = crate::job_wire::report_message(&rep, &DIGEST).unwrap();
    assert_eq!(
        p.report_sha256.as_deref(),
        Some(hex::encode(calimero_identity::sha256(&message)).as_str())
    );
    assert_eq!(
        p.signature,
        Some(sign_report(&k, &DIGEST, &rep).unwrap()),
        "the job's own signature"
    );
    assert_eq!(p.outputs.len(), 1);
    assert_eq!(p.outputs[0].id, out(1).id);
}

#[test]
fn a_leader_ended_run_has_a_proof_without_report_fields() {
    let mut w = World::new();
    let _b = begin(&mut w, PIPE, &["a"]);
    let _s = start_step(&mut w, PIPE, "a");
    let k = job_key(1);
    let _a = w.assign("p1.a.0", &k);
    let _c = w.push(&ComponentCmd::PipelineCancel(Box::new(
        PipelineCancelEntry {
            run: PIPE.into(),
            ts_ms: 7,
        },
    )));
    let entry = leader(&w, "p1.a.0", FinalOutcome::Cancelled);
    let _f = w.finish(entry);
    let p = proof_of(&w, "p1.a.0");
    assert_eq!(p.outcome, "cancelled");
    assert!(p.report_sha256.is_none() && p.signature.is_none());
    assert!(p.job_key.is_some(), "the attempt it was assigned to");
    assert!(p.outputs.is_empty());
}

#[test]
fn a_failed_job_run_keeps_its_proof_with_the_reason() {
    let mut w = World::new();
    let _b = begin(&mut w, PIPE, &["a"]);
    let _s = start_step(&mut w, PIPE, "a");
    let k = job_key(1);
    let _a = w.assign("p1.a.0", &k);
    let failed = trapped(&w, "p1.a.0", &k);
    let _f = w.finish(failed);
    let p = proof_of(&w, "p1.a.0");
    assert_eq!(p.outcome, "failed:trap");
    assert!(p.signature.is_some());
}

#[test]
fn a_cached_run_writes_no_proof_and_the_step_remembers_its_key() {
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k1", 1, 9);
    let _a = start_cached(&mut w, "p2", vec![hit(0, "k1")], 20);
    assert!(w.r.machine.step_proof("p2.a.0").is_none());
    let step = &pipeline(&w, "p2").steps["a"];
    assert_eq!(step.cached_keys.get(&0).map(String::as_str), Some("k1"));
}

#[test]
fn a_dropped_pipeline_run_drops_its_proofs() {
    let mut w = World::new();
    let _a = begin(&mut w, "first", &["a"]);
    let _s = start_step(&mut w, "first", "a");
    let _r = run_done(&mut w, "first.a.0", 1);
    let proof = w.r.machine.step_proof("first.a.0").unwrap();
    let key = proof.job_key.clone().unwrap();
    assert!(
        proof.job.is_none(),
        "the proof row keeps the shape a release before reads"
    );
    assert!(
        w.r.machine.job_evidence("first.a.0").is_some(),
        "a reported run keeps what its job signed"
    );
    let doc = w.r.machine.job_attestation("first", &key).unwrap();
    assert_eq!(doc.job_key.as_deref(), Some(key.as_str()));
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("first").is_none());
    assert!(w.r.machine.step_proof("first.a.0").is_none());
    assert!(w.r.machine.job_attestation("first", &key).is_none());
    assert!(w.r.machine.job_evidence("first.a.0").is_none());
}

#[test]
fn two_replicas_fed_the_same_entries_hold_the_same_proofs() {
    let run = || {
        let mut w = World::new();
        let _b = begin(&mut w, PIPE, &["a"]);
        let _s = start_step(&mut w, PIPE, "a");
        let _r = run_done(&mut w, "p1.a.0", 1);
        w
    };
    let (a, b) = (run(), run());
    assert_eq!(proof_of(&a, "p1.a.0"), proof_of(&b, "p1.a.0"));
}

#[test]
fn a_pipeline_run_records_its_input_files_as_they_were_at_start() {
    let mut w = World::new();
    let _b = begin(&mut w, PIPE, &["a"]);
    let run = pipeline(&w, PIPE);
    let held = &run.input_files[&fid(INPUT)];
    assert_eq!(held.id, fid(INPUT));
}

#[test]
fn a_receipt_still_lists_every_run_after_the_run_records_were_dropped() {
    let total = FINISHED_RUNS_KEPT + 20;
    let mut w = World::new();
    let _b = begin(&mut w, PIPE, &["a"]);
    let n = u32::try_from(total).unwrap();
    let _s = fan_start(&mut w, "a", n, n, 16);
    let mut from = 0;
    while from < total {
        let to = (from + 16).min(total);
        if from > 0 {
            let m = more(&mut w, "a", from, to);
            assert!(m.status == Status::Ok, "{from}: {m:?}");
        }
        for i in from..to {
            let _r = run_failed(&mut w, &format!("p1.a.{i}"));
        }
        from = to;
    }
    assert_eq!(
        pipeline(&w, PIPE).state,
        PipelineState::SucceededWithFailures
    );
    assert!(
        w.r.machine.run_record("p1.a.0").is_none(),
        "the first run's record is gone"
    );
    let source = crate::api::pipeline_receipt::ReceiptSource {
        proofs: (0..total)
            .filter_map(|i| {
                let id = format!("p1.a.{i}");
                Some((id.clone(), w.r.machine.step_proof(&id)?))
            })
            .collect(),
        run: pipeline(&w, PIPE),
        jobs: BTreeMap::new(),
    };
    let receipt =
        crate::api::pipeline_receipt::build_receipt(1, &"cc".repeat(32), "app", &source, &[0; 32]);
    assert_eq!(receipt.steps["a"].runs.len(), total);
    assert_eq!(receipt.modules["self"], "compute-v1");
    assert_eq!(receipt.inputs["in"].len(), 1);
}

#[test]
fn a_receipt_marks_cached_runs_with_their_key_and_keeps_index_order() {
    use calimero_client::receipt::RunEntry;
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k1", 1, 9);
    let _b = begin(&mut w, "p3", &["a"]);
    let fan = FanOut {
        total: 2,
        items: 2,
        batch: 1,
        allowed: 0,
    };
    let _d = decide(
        &mut w,
        "p3",
        "a",
        StepVerdict::Start {
            runs: vec![step_run("p3", "a", 1)],
            fan,
            cached: vec![hit(0, "k1")],
        },
    );
    let _r = run_done(&mut w, "p3.a.1", 2);
    let source = crate::api::pipeline_receipt::ReceiptSource {
        run: pipeline(&w, "p3"),
        proofs: std::iter::once("p3.a.1")
            .filter_map(|id| Some((id.to_owned(), w.r.machine.step_proof(id)?)))
            .collect(),
        jobs: BTreeMap::new(),
    };
    let receipt =
        crate::api::pipeline_receipt::build_receipt(1, &"cc".repeat(32), "app", &source, &[0; 32]);
    let runs = &receipt.steps["a"].runs;
    assert!(
        matches!(&runs[0], RunEntry::Cached(c) if c.index == 0 && c.cache_key == "k1"),
        "{runs:?}"
    );
    assert!(
        matches!(&runs[1], RunEntry::Ran(p) if p.index == 1),
        "{runs:?}"
    );
}

/// The stored row of `key` in `table`, as its bytes.
fn table_row(w: &World, table: &str, key: &[KeyPart]) -> Option<Vec<u8>> {
    use calimero_collections::Store as _;
    let mut parts = vec![KeyPart::Str(table.into()), KeyPart::Str("r".into())];
    parts.extend_from_slice(key);
    let store = w.r.machine.state.component.tables.store();
    store.get(&calimero_collections::encoding::key::encode(&parts))
}

fn record_len(w: &World, id: &str) -> usize {
    table_row(w, "pipelines", &[KeyPart::Str(id.into())])
        .unwrap()
        .len()
}

fn item_row_exists(w: &World, run: &str, step: &str, index: u32) -> bool {
    let key = (run.to_owned(), step.to_owned(), index);
    w.r.machine
        .state
        .component
        .tables
        .step_items()
        .contains_key(&key)
}

/// Runs `0..total` of step `a` to done, `wave` at a time, each finishing in reverse order within
/// its wave, run `i` making output `i + 1` and result `i`. `seen` gets the record's size after
/// each completion.
fn finish_fan_out(w: &mut World, total: usize, wave: usize, mut seen: impl FnMut(&World)) {
    let _a = begin(w, PIPE, &["a"]);
    let _s = fan_start(w, "a", total as u32, 0, wave.min(total));
    for first in (0..total).step_by(wave) {
        let end = (first + wave).min(total);
        if first > 0 {
            let a = more(w, "a", first, end);
            assert!(a.status == Status::Ok, "{a:?}");
        }
        for i in (first..end).rev() {
            let n = u8::try_from(i + 1).unwrap();
            let _r = run_done_with_result(w, &format!("p1.a.{i}"), n, i.to_string().as_bytes());
            seen(w);
        }
    }
}

#[test]
fn a_step_completion_rewrites_a_record_whose_size_does_not_grow_with_the_fan_out() {
    let mut w = World::new();
    let mut sizes = Vec::new();
    finish_fan_out(&mut w, 200, 32, |w| sizes.push(record_len(w, PIPE)));
    let (first, before_last) = (sizes[0], sizes[sizes.len() - 2]);
    assert!(
        before_last <= first + 32,
        "the record grew from {first} to {before_last} bytes"
    );
}

#[test]
fn a_step_s_runs_read_back_in_index_order() {
    let mut w = World::new();
    finish_fan_out(&mut w, 105, 60, |_| {});
    let step = &pipeline(&w, PIPE).steps["a"];
    assert_eq!(step.status, StepStatus::Succeeded);
    let ids: Vec<String> = step.outputs().map(|o| o.id.clone()).collect();
    let want: Vec<String> = (0..105).map(|i| out(i + 1).id).collect();
    assert_eq!(ids, want);
    let results: Vec<String> = step
        .run_results
        .values()
        .map(|b| String::from_utf8(b.0.clone()).unwrap())
        .collect();
    let want: Vec<String> = (0..105).map(|i| i.to_string()).collect();
    assert_eq!(results, want);
    assert_eq!(step.runs.len(), 105);
    assert_eq!(step.runs[104], "p1.a.104");
}

#[test]
fn a_step_s_item_rows_read_in_index_order() {
    let mut w = World::new();
    finish_fan_out(&mut w, 12, 12, |_| {});
    let tables = &w.r.machine.state.component.tables;
    let indexes: Vec<u32> = crate::component::pipelines::step_items(tables, PIPE, "a")
        .into_iter()
        .map(|(i, _)| i)
        .collect();
    assert_eq!(indexes, (0..12).collect::<Vec<_>>());
}

#[test]
fn dropping_an_ended_run_deletes_its_item_rows_and_unpins_its_outputs() {
    let mut w = World::new();
    let _a = begin(&mut w, "first", &["a"]);
    let _s = decide(
        &mut w,
        "first",
        "a",
        StepVerdict::Start {
            runs: runs_of("first", "a", 0, 2),
            fan: FanOut {
                total: 2,
                items: 2,
                batch: 1,
                allowed: 0,
            },
            cached: Vec::new(),
        },
    );
    let _r = run_done_with_result(&mut w, "first.a.0", 1, b"x");
    let _r = run_done(&mut w, "first.a.1", 2);
    assert_eq!(pipeline(&w, "first").state, PipelineState::Succeeded);
    assert!(item_row_exists(&w, "first", "a", 0) && item_row_exists(&w, "first", "a", 1));
    assert_eq!((refs(&w, 1), refs(&w, 2)), (1, 1));
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("first").is_none());
    assert!(!item_row_exists(&w, "first", "a", 0) && !item_row_exists(&w, "first", "a", 1));
    assert_eq!((refs(&w, 1), refs(&w, 2)), (0, 0));
}

#[test]
fn a_later_step_fans_out_over_an_earlier_step_s_outputs_from_rows() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a", "b"]);
    let _s = fan_start(&mut w, "a", 3, 0, 3);
    for i in [2, 0, 1] {
        let _r = run_done_with_result(&mut w, &format!("p1.a.{i}"), i + 1, &[b'0' + i]);
    }
    let p = pipeline(&w, PIPE);
    let a = &p.steps["a"];
    let ids: Vec<&str> = a.outputs().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, [out(1).id, out(2).id, out(3).id]);
    let results: Vec<&[u8]> = a.run_results.values().map(|b| &b.0[..]).collect();
    assert_eq!(results, [&b"0"[..], b"1", b"2"]);
    assert!(a.status.is_ok() && p.steps["b"].status == StepStatus::Pending);
    assert!(item_row_exists(&w, PIPE, "a", 2));
}

/// Replaces the stored item row of `run`'s step `a` index `index` with `row`, or deletes it.
fn tamper_item(w: &World, run: &str, index: u32, row: Option<&[u8]>) {
    use calimero_collections::Store as _;
    let tables = &w.r.machine.state.component.tables;
    let Some(row) = row else {
        let _gone = tables
            .step_items()
            .remove(&(run.to_owned(), "a".to_owned(), index));
        return;
    };
    let key = calimero_collections::encoding::key::encode(&[
        KeyPart::Str("stepItems".into()),
        KeyPart::Str("r".into()),
        KeyPart::Str(run.into()),
        KeyPart::Str("a".into()),
        KeyPart::Int(index.into()),
    ]);
    tables.store().clone().put(&key, row).unwrap();
}

fn three_runs_done(w: &mut World) {
    let _a = begin(w, PIPE, &["a"]);
    let _s = fan_start(w, "a", 3, 0, 3);
    for i in 0..3u8 {
        let _r = run_done_with_result(w, &format!("p1.a.{i}"), i + 1, &[b'0' + i]);
    }
}

#[test]
fn a_missing_or_corrupt_item_row_flags_the_step_instead_of_shortening_it() {
    let mut w = World::new();
    three_runs_done(&mut w);
    assert!(!pipeline(&w, PIPE).steps["a"].items_unreadable);
    tamper_item(&w, PIPE, 1, None);
    let a = &pipeline(&w, PIPE).steps["a"];
    assert!(a.items_unreadable, "a finished run's row is gone");
    tamper_item(&w, PIPE, 1, Some(b"not json"));
    assert!(pipeline(&w, PIPE).steps["a"].items_unreadable, "corrupt");
}

#[test]
fn a_failed_run_leaves_an_empty_row_so_a_tolerated_failure_is_not_a_lost_row() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = fan_start(&mut w, "a", 2, 1, 2);
    let _f = run_failed(&mut w, "p1.a.0");
    let _r = run_done_with_result(&mut w, "p1.a.1", 2, b"1");
    let a = &pipeline(&w, PIPE).steps["a"];
    assert_eq!((a.status, a.failed_items), (StepStatus::Succeeded, 1));
    assert!(!a.items_unreadable);
    assert!(item_row_exists(&w, PIPE, "a", 0));
}

#[test]
fn the_head_read_carries_counters_and_no_item_data() {
    let mut w = World::new();
    three_runs_done(&mut w);
    let head = w.r.machine.pipeline_head(PIPE).unwrap();
    let a = &head.steps["a"];
    assert_eq!((a.started, a.finished), (3, 3));
    assert!(a.runs.is_empty() && a.run_outputs.is_empty() && a.run_results.is_empty());
    assert_eq!(pipeline(&w, PIPE).steps["a"].run_outputs.len(), 3);
}

#[test]
fn a_run_name_or_step_name_with_a_slash_is_refused() {
    let mut w = World::new();
    assert_eq!(why(&begin(&mut w, "a/b", &["a"])), BAD_START);
    assert_eq!(why(&begin(&mut w, PIPE, &["x/y"])), BAD_START);
    assert!(w.r.machine.active_pipelines().is_empty());
}

#[test]
fn a_fan_out_failed_between_waves_for_unreadable_items_ends_the_run() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let a = decide(
        &mut w,
        PIPE,
        "a",
        StepVerdict::Failed {
            reason: "ITEMS_UNREADABLE".into(),
        },
    );
    assert!(a.status == Status::Ok, "{a:?}");
    let _r = run_failed(&mut w, "p1.a.0");
    let p = pipeline(&w, PIPE);
    assert_eq!(p.state, PipelineState::Failed);
    assert_eq!(p.steps["a"].reason.as_deref(), Some("ITEMS_UNREADABLE"));
    assert!(w.r.machine.active_pipelines().is_empty());
}

fn held(w: &World, n: u8) -> bool {
    let record = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(n)];
    record.file.held
}

fn begin_final(w: &mut World, id: &str, steps: &[&str], names: &[&str]) -> Applied {
    let final_steps = names.iter().map(|s| (*s).to_owned()).collect();
    w.push(&ComponentCmd::PipelineStart(Box::new(PipelineStartEntry {
        final_steps: Some(final_steps),
        ..start_entry(id, steps)
    })))
}

#[test]
fn a_run_with_final_steps_holds_its_inputs_and_the_outputs_of_every_other_step() {
    let mut w = World::new();
    assert!(!held(&w, INPUT));
    let _a = begin_final(&mut w, PIPE, &["a", "b"], &["b"]);
    assert!(held(&w, INPUT), "the input is held from the start");
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    let _s = start_step(&mut w, PIPE, "b");
    let _r = run_done(&mut w, "p1.b.0", 2);
    assert!(held(&w, 1), "an intermediate output is held");
    assert!(!held(&w, 2), "a final step's output is not");
    let blobs = &w.r.machine.state.component.blobs;
    let can_leave = |n: u8| {
        let record = &blobs.records[&FileMark::fixture_id(n)];
        record.file.leaves()
    };
    assert!(!can_leave(1), "a held output does not leave");
    assert!(can_leave(2));
}

#[test]
fn a_run_without_final_steps_holds_nothing() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    assert!(!held(&w, INPUT) && !held(&w, 1));
}

#[test]
fn a_run_naming_no_final_step_holds_every_output() {
    let mut w = World::new();
    let _a = begin_final(&mut w, PIPE, &["a"], &[]);
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    assert!(held(&w, 1));
}

/// Starts `id` under `final_steps` and answers its one step `a` from the cache entry `k1`.
fn hit_under(w: &mut World, id: &str, names: &[&str]) {
    let _b = begin_final(w, id, &["a"], names);
    let start = StepVerdict::Start {
        runs: Vec::new(),
        fan: FanOut::SINGLE,
        cached: vec![hit(0, "k1")],
    };
    let a = decide_at(w, id, "a", start, 20);
    assert!(a.status == Status::Ok, "{a:?}");
}

#[test]
fn a_cache_hit_of_a_step_the_run_does_not_hand_out_is_held() {
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k1", 1, 9);
    assert!(!held(&w, 1), "the earlier run had no final steps");
    hit_under(&mut w, "p2", &["other"]);
    assert!(held(&w, 1));
}

#[test]
fn a_cache_hit_of_a_final_step_is_not_held() {
    let mut w = World::new();
    make_entry(&mut w, PIPE, "k1", 1, 9);
    hit_under(&mut w, "p2", &["a"]);
    assert!(!held(&w, 1));
}

fn leaves(w: &World, n: u8) -> bool {
    let record = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(n)];
    record.file.leaves()
}

/// Pipeline `id` runs the keyed step `a` to done, with output `n`, under final steps `names`.
fn make_final_entry(w: &mut World, id: &str, key: &str, n: u8, names: &[&str]) {
    let _b = begin_final(w, id, &["a"], names);
    let runs = vec![keyed(id, "a", 0, key)];
    let _s = decide(
        w,
        id,
        "a",
        StepVerdict::Start {
            runs,
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    let _r = run_done(w, &format!("{id}.a.0"), n);
}

#[test]
fn a_done_final_after_its_step_settled_leaves_its_output_held() {
    let mut w = World::new();
    let _a = begin_final(&mut w, PIPE, &["a"], &["a"]);
    let _s = fan_start(&mut w, "a", 3, 0, 1);
    let k = job_key(1);
    let _assigned = w.assign("p1.a.0", &k);
    let fail = StepVerdict::Failed {
        reason: "PIPELINE_UNAVAILABLE".into(),
    };
    let _f = decide(&mut w, PIPE, "a", fail);
    assert_eq!(status(&w, PIPE, "a"), StepStatus::Failed);
    let late = done_with(&w, "p1.a.0", &k, 1);
    let r = w.finish(late);
    assert!(r.status == Status::Ok, "{r:?}");
    assert!(
        held(&w, 1),
        "a late output of even a final step is not delivered"
    );
    assert!(!leaves(&w, 1));
}

#[test]
fn another_runs_use_of_a_final_output_does_not_hide_it() {
    let mut w = World::new();
    make_final_entry(&mut w, "p2", "k1", 1, &["a"]);
    assert!(leaves(&w, 1));
    hit_under(&mut w, "p1", &["other"]);
    assert!(held(&w, 1), "p1 hides it as an intermediate");
    assert!(leaves(&w, 1), "p2 still hands it out");
}

#[test]
fn a_final_output_used_as_another_runs_input_stays_visible() {
    let mut w = World::new();
    make_final_entry(&mut w, "p2", "k1", 1, &["a"]);
    let _b = w.push(&ComponentCmd::PipelineStart(Box::new(PipelineStartEntry {
        inputs: BTreeMap::from([("in".to_owned(), vec![fid(1)])]),
        final_steps: Some(BTreeSet::new()),
        ..start_entry("p3", &["a"])
    })));
    assert!(held(&w, 1) && leaves(&w, 1));
}

#[test]
fn a_file_is_hidden_again_once_the_run_that_handed_it_out_is_dropped() {
    let mut w = World::new();
    make_final_entry(&mut w, "p2", "k1", 1, &["a"]);
    hit_under(&mut w, "p1", &["other"]);
    assert!(leaves(&w, 1));
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("p2").is_none());
    assert!(!leaves(&w, 1), "only p1, which hides it, is left");
}

#[test]
fn a_start_naming_final_steps_in_one_record_and_none_in_the_other_is_the_same_start() {
    let mut w = World::new();
    let _a = begin(&mut w, PIPE, &["a"]);
    let again = begin_final(&mut w, PIPE, &["a"], &["a"]);
    assert!(again.status == Status::Ok, "{again:?}");
    let _x = begin_final(&mut w, "p9", &["a"], &["a"]);
    assert_eq!(why(&begin_final(&mut w, "p9", &["a"], &["b"])), KNOWN);
}

#[test]
fn a_held_file_is_in_no_list_but_still_counts_toward_the_apps_files() {
    let mut w = World::new();
    let before = w.r.machine.storage_stats();
    let _a = begin_final(&mut w, PIPE, &["a"], &["a"]);
    let after = w.r.machine.storage_stats();
    assert_eq!(
        after.files.len() + 1,
        before.files.len(),
        "the input left the list"
    );
    assert_eq!(
        after.hidden_files,
        before.hidden_files + 1,
        "and is still counted"
    );
}

const HOUR: u64 = 60 * 60 * 1_000;
const DAY: u64 = 24 * HOUR;

fn final_refs(w: &World, n: u8) -> u32 {
    let record = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(n)];
    record.file.final_refs
}

fn has_file(w: &World, n: u8) -> bool {
    w.r.machine
        .state
        .component
        .blobs
        .records
        .contains_key(&FileMark::fixture_id(n))
}

/// A start whose run follows the file retention rules: `finals` name the steps whose outputs
/// are the run's final outputs. Built as JSON so the field is the wire shape.
fn begin_retaining(w: &mut World, id: &str, steps: &[&str], finals: &[&str]) -> Applied {
    retained_start(w, start_entry(id, steps), finals)
}

fn retained_start(w: &mut World, entry: PipelineStartEntry, finals: &[&str]) -> Applied {
    let mut v = serde_json::to_value(ComponentCmd::PipelineStart(Box::new(entry))).unwrap();
    v["args"]["finalSteps"] = serde_json::json!(finals);
    v["args"]["retention"] = serde_json::json!({});
    w.last += 1;
    w.r.apply(w.last, &raw_entry(&v))
}

fn sweep(w: &mut World, ts_ms: u64) -> Applied {
    let cmd = serde_json::json!({ "op": "componentSweep", "args": { "ts_ms": ts_ms } });
    w.last += 1;
    w.r.apply(w.last, &raw_entry(&cmd))
}

fn end_ms(w: &World, id: &str) -> u64 {
    pipeline(w, id).end_ts_ms.expect("the run has not ended")
}

#[test]
fn an_input_is_released_once_the_retry_window_after_the_run_ends_has_passed() {
    let mut w = World::new();
    let base = refs(&w, INPUT);
    let a = begin_retaining(&mut w, "first", &["a"], &["a"]);
    assert_eq!(a.status, Status::Ok, "{a:?}");
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY - 1);
    assert_eq!(refs(&w, INPUT), base + 1, "held while a retry may come");
    let _w = sweep(&mut w, end + DAY);
    assert_eq!(refs(&w, INPUT), base, "released once the window passed");
    assert!(has_file(&w, INPUT), "idle for an hour first");
    let _w = sweep(&mut w, end + DAY + HOUR + 1);
    assert!(
        !has_file(&w, INPUT),
        "forgotten with no entry but the sweep"
    );
    let head = &w.r.machine.state.component.head;
    assert!(head.collect_files.contains_key(&fid(INPUT)), "quota queued");
}

#[test]
fn a_retry_inside_the_window_still_holds_its_input_and_one_after_it_is_refused() {
    let mut w = World::new();
    let _a = begin_retaining(&mut w, "first", &["a"], &["a"]);
    let _s = decide(
        &mut w,
        "first",
        "a",
        StepVerdict::Failed { reason: "X".into() },
    );
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY - 1);
    let retry = PipelineStartEntry {
        retry_of: Some("first".into()),
        ts_ms: end + DAY - 1,
        ..start_entry("second", &["a"])
    };
    let a = retained_start(&mut w, retry, &["a"]);
    assert_eq!(a.status, Status::Ok, "{a:?}");
    let _w = sweep(&mut w, end + DAY + HOUR + 10);
    assert!(has_file(&w, INPUT), "the retry holds it");
    let _s = decide(&mut w, "second", "a", StepVerdict::Skipped);
    let end2 = end_ms(&w, "second");
    let _w = sweep(&mut w, end2 + DAY);
    let _w = sweep(&mut w, end2 + DAY + HOUR + 10);
    let late = PipelineStartEntry {
        retry_of: Some("second".into()),
        ts_ms: end2 + DAY + HOUR + 10,
        ..start_entry("third", &["a"])
    };
    let a = retained_start(&mut w, late, &["a"]);
    assert_eq!(why(&a), INPUT_NOT_HELD);
}

#[test]
fn an_intermediate_goes_with_the_run_and_a_final_output_after_the_retention() {
    let mut w = World::new();
    let _a = begin_retaining(&mut w, PIPE, &["a", "b"], &["b"]);
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    let _s = start_step(&mut w, PIPE, "b");
    let _r = run_done(&mut w, "p1.b.0", 2);
    let end = end_ms(&w, PIPE);
    assert_eq!(pipeline(&w, PIPE).state, PipelineState::Succeeded);
    assert_eq!(
        (refs(&w, 1), refs(&w, 2)),
        (0, 1),
        "the intermediate is not held"
    );
    let _w = sweep(&mut w, end + HOUR + 1);
    assert!((!has_file(&w, 1)) && has_file(&w, 2));
    let _w = sweep(&mut w, end + 7 * DAY - 1);
    assert!(has_file(&w, 2), "inside the retention");
    let _w = sweep(&mut w, end + 7 * DAY);
    assert_eq!(refs(&w, 2), 0);
    let _w = sweep(&mut w, end + 7 * DAY + HOUR + 1);
    assert!(!has_file(&w, 2), "gone after the retention");
}

#[test]
fn a_cached_intermediate_stays_for_the_cache_window_and_no_longer() {
    let mut w = World::new();
    let first = start_entry(PIPE, &["a"]);
    let _a = retained_start(&mut w, first, &["b"]);
    let _s = decide(
        &mut w,
        PIPE,
        "a",
        StepVerdict::Start {
            runs: vec![keyed(PIPE, "a", 0, "k1")],
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    let k = job_key(1);
    let _a = w.assign("p1.a.0", &k);
    let mut done = done_with(&w, "p1.a.0", &k, 1);
    done.ts_ms = 9;
    let _f = w.finish(done);
    assert_eq!(refs(&w, 1), 1, "the cache entry alone holds it");
    let _w = sweep(&mut w, 9 + 7 * DAY - 1);
    assert!(has_file(&w, 1) && refs(&w, 1) == 1);
    let _w = sweep(&mut w, 9 + 7 * DAY);
    assert_eq!(refs(&w, 1), 0, "the cache let it go");
    let _w = sweep(&mut w, 9 + 7 * DAY + HOUR + 1);
    assert!(!has_file(&w, 1));
}

#[test]
fn a_released_hold_is_not_released_again_when_the_record_is_dropped() {
    let mut w = World::new();
    let base = refs(&w, INPUT);
    let _a = begin_retaining(&mut w, "first", &["a"], &["a"]);
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "first");
    let _a = begin(&mut w, "other", &["a"]);
    let _w = sweep(&mut w, end + DAY);
    assert_eq!(refs(&w, INPUT), base + 1, "only the other run holds it");
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("first").is_none());
    let kept = u64::try_from(FINISHED_PIPELINE_RUNS_KEPT).unwrap();
    assert_eq!(
        refs(&w, INPUT),
        base + 1 + kept,
        "dropping took nothing from the others"
    );
}

#[test]
fn a_run_without_the_retention_mark_keeps_the_earlier_rules() {
    let mut w = World::new();
    let base = refs(&w, INPUT);
    let _a = begin(&mut w, "first", &["a"]);
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + 30 * DAY);
    assert_eq!(
        refs(&w, INPUT),
        base + 1,
        "held until the record is dropped"
    );
}

/// Runs one keyed step `a` of `id` to done at `ts_ms`, the run retaining under `finals`.
fn keyed_retaining_run(w: &mut World, id: &str, finals: &[&str], key: &str, n: u8, ts_ms: u64) {
    let a = begin_retaining(w, id, &["a"], finals);
    assert_eq!(a.status, Status::Ok, "{a:?}");
    let runs = vec![keyed(id, "a", 0, key)];
    let _s = decide(
        w,
        id,
        "a",
        StepVerdict::Start {
            runs,
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    let run = format!("{id}.a.0");
    let k = job_key(1);
    let _a = w.assign(&run, &k);
    let mut done = done_with(w, &run, &k, n);
    done.ts_ms = ts_ms;
    let a = w.finish(done);
    assert!(a.status == Status::Ok && !a.conflict, "{a:?}");
}

#[test]
fn a_final_output_swept_at_seven_days_is_not_released_again_when_its_record_is_dropped() {
    let mut w = World::new();
    keyed_retaining_run(&mut w, "first", &["a"], "k1", 1, 9);
    hit_under(&mut w, "p2", &["a"]);
    assert_eq!(refs(&w, 1), 3, "the first run, the cache entry and p2");
    assert_eq!(final_refs(&w, 1), 2, "two runs hand it out");
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + 7 * DAY);
    assert_eq!(refs(&w, 1), 2, "the first run's hold went");
    assert_eq!(final_refs(&w, 1), 1, "and its claim to hand it out");
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT - 1 {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("first").is_none());
    assert_eq!(refs(&w, 1), 2, "dropping the record took no second hold");
    assert_eq!(final_refs(&w, 1), 1, "nor a second claim");
}

#[test]
fn a_final_step_name_the_run_has_no_step_for_makes_every_output_an_intermediate() {
    let mut w = World::new();
    let _a = begin_retaining(&mut w, PIPE, &["a"], &["nope"]);
    let _s = start_step(&mut w, PIPE, "a");
    let _r = run_done(&mut w, "p1.a.0", 1);
    assert_eq!(pipeline(&w, PIPE).state, PipelineState::Succeeded);
    assert_eq!(refs(&w, 1), 0, "released with the run");
}

#[test]
fn a_retry_after_the_window_is_refused_though_the_cache_still_holds_its_step() {
    let mut w = World::new();
    keyed_retaining_run(&mut w, "first", &[], "k1", 1, 9);
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY);
    let _w = sweep(&mut w, end + DAY + HOUR + 1);
    assert!(
        entry(&w, "k1").is_some() && has_file(&w, 1),
        "the cache holds the output"
    );
    assert!(!has_file(&w, INPUT), "the input is gone");
    let retry = PipelineStartEntry {
        retry_of: Some("first".into()),
        ts_ms: end + DAY + HOUR + 1,
        ..start_entry("second", &["a"])
    };
    assert_eq!(why(&retained_start(&mut w, retry, &[])), INPUT_NOT_HELD);
}

fn upload_by(w: &mut World, n: u8, who: &str) {
    w.last += 1;
    let cmd = file_by(n, 0, None, Some(who));
    let a = w.r.apply(w.last, &cmd);
    assert!(a.status == Status::Ok, "{a:?}");
}

fn begin_with(w: &mut World, id: &str, inputs: &[u8], account: &str, names: &[&str]) -> Applied {
    let final_steps = names.iter().map(|s| (*s).to_owned()).collect();
    w.push(&ComponentCmd::PipelineStart(Box::new(PipelineStartEntry {
        inputs: BTreeMap::from([("in".to_owned(), inputs.iter().map(|n| fid(*n)).collect())]),
        caller: Caller::Account {
            account: account.into(),
        },
        final_steps: Some(final_steps),
        ..start_entry(id, &["a"])
    })))
}

#[test]
fn a_start_names_a_file_that_leaves_or_its_own_held_upload_and_no_other() {
    let mut w = World::new();
    upload_by(&mut w, 7, "alice");
    upload_by(&mut w, 8, "bob");
    let first = begin_with(&mut w, "p0", &[7, 8], "alice", &[]);
    assert!(
        first.status == Status::Ok,
        "both were plain uploads: {first:?}"
    );
    assert!(held(&w, 7) && held(&w, 8));
    let again = begin_with(&mut w, "p1", &[7], "alice", &[]);
    assert!(
        again.status == Status::Ok,
        "alice reuses her own upload: {again:?}"
    );
    assert_eq!(
        why(&begin_with(&mut w, "p2", &[8], "alice", &[])),
        INPUT_NOT_HELD
    );
    assert_eq!(
        why(&begin_with(&mut w, "p3", &[7], "bob", &[])),
        INPUT_NOT_HELD
    );
}

/// A file is named by its bytes, so a step that writes its input back out makes the very file
/// alice uploaded, now also a held output. From `Feature::OwnUploadsAsInputs` (`ownUploads`) she
/// still names her upload; an entry without the flag is judged as it was, and bob never names it.
#[test]
fn an_upload_a_run_also_made_stays_its_uploaders_to_name_with_own_uploads() {
    let mut w = World::new();
    upload_by(&mut w, 7, "alice");
    let _a = begin_final(&mut w, "p5", &["a", "b"], &["b"]);
    let _s = start_step(&mut w, "p5", "a");
    let made = run_done(&mut w, "p5.a.0", 7);
    assert_eq!(made.status, Status::Ok, "{made:?}");
    assert!(
        held(&w, 7) && !leaves(&w, 7),
        "an intermediate output is held"
    );
    let seal = |w: &World| {
        w.r.machine.state.component.blobs.records[&FileMark::fixture_id(7)]
            .file
            .clone()
    };
    assert!(seal(&w).output, "the upload is also the step's output");
    assert_eq!(seal(&w).uploader.as_deref(), Some("alice"));

    let own = |w: &mut World, id: &str, account: &str, own_uploads: bool| {
        w.push(&ComponentCmd::PipelineStart(Box::new(PipelineStartEntry {
            inputs: BTreeMap::from([("in".to_owned(), vec![fid(7)])]),
            caller: Caller::Account {
                account: account.into(),
            },
            final_steps: Some(BTreeSet::from(["a".to_owned()])),
            own_uploads,
            ..start_entry(id, &["a"])
        })))
    };
    assert_eq!(
        why(&own(&mut w, "p6", "alice", false)),
        INPUT_NOT_HELD,
        "the earlier rule replays"
    );
    assert_eq!(
        why(&own(&mut w, "p7", "bob", true)),
        INPUT_NOT_HELD,
        "not bob's upload"
    );
    let again = own(&mut w, "p8", "alice", true);
    assert_eq!(
        again.status,
        Status::Ok,
        "alice names her own upload: {again:?}"
    );
}

#[test]
fn a_start_cannot_name_another_runs_held_output_but_can_name_a_final_one() {
    let mut w = World::new();
    let _a = begin_final(&mut w, "p5", &["a", "b"], &["b"]);
    let _s = start_step(&mut w, "p5", "a");
    let _r = run_done(&mut w, "p5.a.0", 1);
    let _s = start_step(&mut w, "p5", "b");
    let _r = run_done(&mut w, "p5.b.0", 2);
    assert!(held(&w, 1) && !leaves(&w, 1));
    assert_eq!(
        why(&begin_with(&mut w, "p6", &[1], "alice", &["a"])),
        INPUT_NOT_HELD
    );
    let ok = begin_with(&mut w, "p7", &[2], "alice", &["a"]);
    assert!(ok.status == Status::Ok, "{ok:?}");
}

#[test]
fn an_app_started_run_over_a_held_file_is_dropped() {
    let mut w = World::new();
    let _a = begin_final(&mut w, PIPE, &["a"], &["a"]);
    assert!(held(&w, INPUT));
    let _c = w.call(vec![started("r9")], &[]);
    assert!(w.r.machine.run_record("r9").is_none());
}

#[test]
fn a_late_final_of_a_run_whose_record_is_gone_is_held() {
    let mut w = World::new();
    let _a = begin_final(&mut w, PIPE, &["a"], &["a"]);
    let _s = start_step(&mut w, PIPE, "a");
    let k = job_key(1);
    let _assigned = w.assign("p1.a.0", &k);
    let late = done_with(&w, "p1.a.0", &k, 1);
    let _gone = w.r.machine.state.component.tables.pipelines().remove(PIPE);
    let r = w.finish(late);
    assert!(r.status == Status::Ok, "{r:?}");
    assert!(held(&w, 1) && !leaves(&w, 1));
}

#[test]
fn a_run_dropped_over_an_unreadable_item_row_still_releases_its_final_outputs() {
    let mut w = World::new();
    make_final_entry(&mut w, "p2", "k1", 1, &["a"]);
    assert!(leaves(&w, 1));
    hit_under(&mut w, "p1", &["other"]);
    tamper_item(&w, "p2", 0, None);
    for i in 0..FINISHED_PIPELINE_RUNS_KEPT {
        let id = format!("n{i}");
        let _b = begin(&mut w, &id, &["a"]);
        let _d = decide(&mut w, &id, "a", StepVerdict::Skipped);
    }
    assert!(w.r.machine.pipeline_run("p2").is_none());
    assert!(
        !leaves(&w, 1),
        "the count came from the run's record, not its rows"
    );
}

#[test]
fn re_applying_a_file_keeps_its_hold_and_its_final_count() {
    let mut w = World::new();
    make_final_entry(&mut w, "p2", "k1", 1, &["a"]);
    hit_under(&mut w, "p1", &["other"]);
    let id = FileMark::fixture_id(1);
    let before = w.r.machine.state.component.blobs.records[&id].clone();
    assert!(before.file.held && before.file.final_refs == 1);
    let state = w.r.engine.group_state(5);
    let mut tx = calimero_log::StateTx::new(&state);
    w.r.machine
        .state
        .component
        .blobs
        .add_output(&mut tx, &out(1), 99, &[]);
    assert_eq!(w.r.machine.state.component.blobs.records[&id], before);
}

fn begin_as(w: &mut World, id: &str, inputs: &[u8], caller: Caller) -> Applied {
    w.push(&ComponentCmd::PipelineStart(Box::new(PipelineStartEntry {
        inputs: BTreeMap::from([("in".to_owned(), inputs.iter().map(|n| fid(*n)).collect())]),
        caller,
        final_steps: Some(BTreeSet::new()),
        ..start_entry(id, &["a"])
    })))
}

#[test]
fn a_pipeline_key_names_its_own_held_upload_again() {
    let mut w = World::new();
    let name = crate::node::key_uploader("a", "k1");
    upload_by(&mut w, 7, &name);
    let key = || Caller::ApiKey {
        key: "k1".into(),
        account: "a".into(),
    };
    let first = begin_as(&mut w, "p0", &[7], key());
    assert!(first.status == Status::Ok, "{first:?}");
    assert!(held(&w, 7));
    let again = begin_as(&mut w, "p1", &[7], key());
    assert!(again.status == Status::Ok, "{again:?}");
    let other = Caller::ApiKey {
        key: "k2".into(),
        account: "a".into(),
    };
    assert_eq!(why(&begin_as(&mut w, "p2", &[7], other)), INPUT_NOT_HELD);
}

/// A retaining run whose step `a` (fan-out of one run, keyed when `key` is set) was failed while
/// its run was still going: the run ended, and the run's own final arrives later with output 1.
fn late_final_after_the_run_ended(w: &mut World, key: Option<&str>) {
    let _a = begin_retaining(w, PIPE, &["a"], &["a"]);
    let run = match key {
        Some(k) => keyed(PIPE, "a", 0, k),
        None => step_run(PIPE, "a", 0),
    };
    let start = StepVerdict::Start {
        runs: vec![run],
        fan: FanOut {
            total: 2,
            items: 2,
            batch: 1,
            allowed: 0,
        },
        cached: Vec::new(),
    };
    let _s = decide(w, PIPE, "a", start);
    let k = job_key(1);
    let _assigned = w.assign("p1.a.0", &k);
    let fail = StepVerdict::Failed {
        reason: "PIPELINE_UNAVAILABLE".into(),
    };
    let _f = decide(w, PIPE, "a", fail);
    assert_eq!(pipeline(w, PIPE).state, PipelineState::Failed);
    let late = done_with(w, "p1.a.0", &k, 1);
    let r = w.finish(late);
    assert!(r.status == Status::Ok && !r.conflict, "{r:?}");
}

#[test]
fn a_step_run_finishing_after_its_run_ended_leaves_no_hold_and_its_output_expires() {
    let mut w = World::new();
    late_final_after_the_run_ended(&mut w, None);
    assert_eq!(refs(&w, 1), 0, "nothing holds the late output");
    let end = end_ms(&w, PIPE);
    let _w = sweep(&mut w, end + 7 * DAY);
    assert!(!has_file(&w, 1), "the late output expired");
}

#[test]
fn a_cached_step_run_finishing_after_its_run_ended_is_held_by_the_cache_alone() {
    let mut w = World::new();
    late_final_after_the_run_ended(&mut w, Some("k1"));
    assert_eq!(refs(&w, 1), 1, "the cache entry alone");
    let end = end_ms(&w, PIPE);
    let _w = sweep(&mut w, end + 8 * DAY);
    let _w = sweep(&mut w, end + 8 * DAY + HOUR + 1);
    assert!(!has_file(&w, 1), "gone once the cache let it go");
}

fn set_result_days(w: &mut World, days: u32) -> Applied {
    let cmd = serde_json::json!({ "op": "componentResultDays", "args": { "days": days } });
    w.last += 1;
    w.r.apply(w.last, &raw_entry(&cmd))
}

/// Ends a run whose only step is its final output, and returns the end time.
fn ended_final_run(w: &mut World, id: &str) -> u64 {
    let _a = begin_retaining(w, id, &["a"], &["a"]);
    let _s = start_step(w, id, "a");
    let _r = run_done(w, &format!("{id}.a.0"), 2);
    end_ms(w, id)
}

#[test]
fn results_are_kept_seven_days_until_a_setting_says_otherwise() {
    let mut w = World::new();
    assert_eq!(w.r.machine.result_days(), 7);
    let end = ended_final_run(&mut w, PIPE);
    let _w = sweep(&mut w, end + 7 * DAY - 1);
    assert_eq!(refs(&w, 2), 1, "inside the default");
    let _w = sweep(&mut w, end + 7 * DAY);
    assert_eq!(refs(&w, 2), 0, "released at the default");
}

#[test]
fn one_day_releases_results_after_one_day() {
    let mut w = World::new();
    let a = set_result_days(&mut w, 1);
    assert_eq!(a.status, Status::Ok, "{a:?}");
    assert_eq!(w.r.machine.result_days(), 1);
    let end = ended_final_run(&mut w, PIPE);
    let _w = sweep(&mut w, end + DAY - 1);
    assert_eq!(refs(&w, 2), 1);
    let _w = sweep(&mut w, end + DAY);
    assert_eq!(refs(&w, 2), 0);
}

#[test]
fn shortening_the_setting_releases_results_already_older_than_it_at_the_next_sweep() {
    let mut w = World::new();
    let end = ended_final_run(&mut w, PIPE);
    let _w = sweep(&mut w, end + 3 * DAY);
    assert_eq!(refs(&w, 2), 1, "held under the default");
    let _a = set_result_days(&mut w, 2);
    assert!(
        w.r.machine.sweep_due(end + 3 * DAY + SWEEP_EVERY_MS),
        "the next sweep has something to release"
    );
    let _w = sweep(&mut w, end + 3 * DAY + SWEEP_EVERY_MS);
    assert_eq!(refs(&w, 2), 0);
}

#[test]
fn lengthening_the_setting_keeps_results_not_yet_released() {
    let mut w = World::new();
    let end = ended_final_run(&mut w, PIPE);
    let _a = set_result_days(&mut w, 30);
    let _w = sweep(&mut w, end + 7 * DAY);
    assert_eq!(refs(&w, 2), 1, "kept past the old default");
    let _w = sweep(&mut w, end + 30 * DAY);
    assert_eq!(refs(&w, 2), 0, "released at the new setting");
}

#[test]
fn a_setting_outside_one_to_ninety_days_changes_nothing() {
    let mut w = World::new();
    for days in [0, 91, u32::MAX] {
        let a = set_result_days(&mut w, days);
        assert_ne!(a.status, Status::Ok, "{days}: {a:?}");
        assert_eq!(w.r.machine.result_days(), 7, "{days}");
    }
    for days in [1, 90] {
        let a = set_result_days(&mut w, days);
        assert_eq!(a.status, Status::Ok, "{days}: {a:?}");
        assert_eq!(w.r.machine.result_days(), days);
    }
}

fn grant(inputs: &[u8]) -> crate::component::run_scope::RunScopeGrant {
    crate::component::run_scope::RunScopeGrant {
        inputs: inputs.iter().map(|file| fid(*file)).collect(),
    }
}

/// A start that follows the retention rules and brings `grant`.
fn granted_start(
    w: &mut World,
    id: &str,
    finals: &[&str],
    grant: &crate::component::run_scope::RunScopeGrant,
) -> Applied {
    let mut entry = start_entry(id, &["a"]);
    entry.run_scope = Some(grant.clone());
    retained_start(w, entry, finals)
}

fn scope_of(w: &World, n: u8) -> Option<String> {
    let blobs = &w.r.machine.state.component.blobs.records;
    blobs[&FileMark::fixture_id(n)].file.scope.clone()
}

#[test]
fn a_run_with_a_scope_moves_an_unreferenced_input_into_it_and_holds_the_scope() {
    let mut w = World::new();
    let a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    assert_eq!(a.status, Status::Ok, "{a:?}");
    assert_eq!(scope_of(&w, INPUT).as_deref(), Some("first"));
    let row = w.r.machine.run_scope("first").expect("the scope is stored");
    assert_eq!(row.holders, BTreeSet::from(["first".to_owned()]));
}

#[test]
fn an_input_the_app_also_refers_to_stays_the_apps() {
    let mut w = World::new();
    let a = begin_retaining(&mut w, "plain", &["a"], &["a"]);
    assert_eq!(a.status, Status::Ok, "{a:?}");
    let a = granted_start(&mut w, "second", &["a"], &grant(&[INPUT]));
    assert_eq!(a.status, Status::Ok, "{a:?}");
    assert_eq!(scope_of(&w, INPUT), None);
}

#[test]
fn the_scope_is_dropped_when_the_inputs_are_released() {
    let mut w = World::new();
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY - 1);
    assert!(w.r.machine.run_scope("first").is_some(), "held for a retry");
    let _w = sweep(&mut w, end + DAY);
    assert!(
        w.r.machine.run_scope("first").is_none(),
        "destroyed with the inputs' release"
    );
}

#[test]
fn a_retry_keeps_the_scope_of_its_input_until_it_releases_it_too() {
    let mut w = World::new();
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let first_end = end_ms(&w, "first");
    let retry = granted_start(&mut w, "retry", &["a"], &grant(&[]));
    assert_eq!(retry.status, Status::Ok, "{retry:?}");
    assert_eq!(
        w.r.machine.run_scope("first").unwrap().holders,
        BTreeSet::from(["first".to_owned(), "retry".to_owned()])
    );
    let _w = sweep(&mut w, first_end + DAY);
    let held =
        w.r.machine
            .run_scope("first")
            .expect("the retry still holds it");
    assert_eq!(held.holders, BTreeSet::from(["retry".to_owned()]));
    let _s = decide(&mut w, "retry", "a", StepVerdict::Skipped);
    let retry_end = end_ms(&w, "retry");
    let _w = sweep(&mut w, retry_end + DAY);
    assert!(w.r.machine.run_scope("first").is_none());
    assert!(w.r.machine.run_scope("retry").is_none());
}

#[test]
fn a_start_whose_input_scope_is_gone_is_refused() {
    let mut w = World::new();
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY);
    // The input is still held by nobody, but it goes with a scope that no longer exists.
    let late = granted_start(&mut w, "late", &["a"], &grant(&[]));
    assert_eq!(why(&late), INPUT_NOT_HELD);
}

#[test]
fn a_run_whose_input_scope_is_gone_can_never_read_it() {
    let mut w = World::new();
    let signer = job_key(1);
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    let _d = start_step(&mut w, "first", "a");
    let step = "first.a.0";
    assert!(
        !w.r.machine.inputs_lost(&w.record(step)),
        "the scope is alive"
    );
    let _at = w.assign(step, &signer);
    let entry = trapped(&w, step, &signer);
    let fin = w.finish(entry);
    assert_eq!(fin.status, Status::Ok, "{fin:?}");
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY);
    assert!(w.r.machine.run_scope("first").is_none());
    assert!(
        w.r.machine.inputs_lost(&w.record(step)),
        "the scope is gone"
    );
}

#[test]
fn a_cached_step_run_whose_outputs_go_with_its_run_writes_no_cache_entry() {
    let mut w = World::new();
    let signer = job_key(1);
    let _a = granted_start(&mut w, "first", &[], &grant(&[]));
    let mut runs = vec![step_run("first", "a", 0)];
    runs[0].cache_key = Some("ck".into());
    let _d = decide(
        &mut w,
        "first",
        "a",
        StepVerdict::Start {
            runs,
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    let _at = w.assign("first.a.0", &signer);
    let mut entry = done_with(&w, "first.a.0", &signer, 3);
    entry.outputs[0].scope = Some("first".into());
    let fin = w.finish(entry);
    assert_eq!(fin.status, Status::Ok, "{fin:?}");
    assert!(
        w.r.machine.cache_entry("ck").is_none(),
        "an intermediate is never cached"
    );
}

#[test]
fn a_cached_step_run_whose_outputs_are_final_writes_its_cache_entry() {
    let mut w = World::new();
    let signer = job_key(1);
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[]));
    let mut runs = vec![step_run("first", "a", 0)];
    runs[0].cache_key = Some("ck".into());
    let _d = decide(
        &mut w,
        "first",
        "a",
        StepVerdict::Start {
            runs,
            fan: FanOut::SINGLE,
            cached: Vec::new(),
        },
    );
    let _at = w.assign("first.a.0", &signer);
    let entry = done_with(&w, "first.a.0", &signer, 3);
    let fin = w.finish(entry);
    assert_eq!(fin.status, Status::Ok, "{fin:?}");
    assert!(w.r.machine.cache_entry("ck").is_some());
}

#[test]
fn an_output_of_another_scope_than_its_steps_is_refused() {
    let signer = job_key(1);
    for (finals, scope) in [(&["a"][..], Some("first")), (&[][..], None)] {
        let mut w = World::new();
        let _a = granted_start(&mut w, "first", finals, &grant(&[]));
        let _d = start_step(&mut w, "first", "a");
        let _at = w.assign("first.a.0", &signer);
        let mut entry = done_with(&w, "first.a.0", &signer, 3);
        entry.outputs[0].scope = scope.map(str::to_owned);
        let fin = w.finish(entry);
        assert_eq!(why(&fin), "output goes with another scope than its step's");
    }
}

#[test]
fn an_input_the_app_stored_a_reference_to_survives_the_scope_and_stays_the_apps() {
    let mut w = World::new();
    let bytes = super::call(w.last, None, vec![store_ref("saved", INPUT)]);
    w.last += 1;
    let stored = w.r.apply(w.last, &bytes);
    assert!(!stored.conflict, "{stored:?}");
    assert_eq!(refs(&w, INPUT), 1, "the app refers to it");
    let a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    assert_eq!(a.status, Status::Ok, "{a:?}");
    assert_eq!(scope_of(&w, INPUT), None);
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY + HOUR + 1);
    assert!(
        w.r.machine.run_scope("first").is_none(),
        "the scope is gone"
    );
    assert!(
        has_file(&w, INPUT),
        "the app's own reference holds the file"
    );
}

/// A file is named by its bytes: the same bytes uploaded again are the app's own file from then
/// on, backed up as any other, and no longer go with the run.
#[test]
fn the_same_bytes_uploaded_again_make_a_run_scoped_file_the_apps() {
    let mut w = World::new();
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    assert_eq!(scope_of(&w, INPUT).as_deref(), Some("first"));
    let a = w.push(&ComponentCmd::File {
        mark: mark(INPUT),
        ts_ms: 7,
        key: None,
        uploader: None,
    });
    assert_eq!(a.status, Status::Ok, "{a:?}");
    assert_eq!(scope_of(&w, INPUT), None);
}

#[test]
fn a_file_entry_cannot_claim_a_run_scope() {
    let mut w = World::new();
    let claimed = FileMark {
        scope: Some("first".into()),
        ..mark(5)
    };
    let a = w.push(&ComponentCmd::File {
        mark: claimed,
        ts_ms: 5,
        key: None,
        uploader: None,
    });
    assert_eq!(a.status, Status::Ok, "{a:?}");
    assert_eq!(scope_of(&w, 5), None);
}

#[test]
fn another_runs_final_output_taken_as_an_input_stays_the_apps_and_survives_the_release() {
    let mut w = World::new();
    let signer = job_key(1);
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[]));
    let _d = start_step(&mut w, "first", "a");
    let _at = w.assign("first.a.0", &signer);
    let fin = w.finish(done_with(&w, "first.a.0", &signer, 3));
    assert_eq!(fin.status, Status::Ok, "{fin:?}");
    assert_eq!(scope_of(&w, 3), None, "a final output is the app's");

    let mut entry = start_entry("second", &["a"]);
    entry.inputs = BTreeMap::from([("in".to_owned(), vec![fid(3)])]);
    entry.run_scope = Some(grant(&[3]));
    let b = retained_start(&mut w, entry, &["a"]);
    assert_eq!(b.status, Status::Ok, "{b:?}");
    assert_eq!(
        scope_of(&w, 3),
        None,
        "the final output was not moved into B's scope"
    );

    let _s = decide(&mut w, "second", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "second");
    let _w = sweep(&mut w, end + DAY);
    assert!(
        w.r.machine.run_scope("second").is_none(),
        "B's scope is gone"
    );
    assert_eq!(scope_of(&w, 3), None);
}

#[test]
fn an_app_call_that_stores_a_reference_to_a_run_scoped_file_is_refused() {
    let mut w = World::new();
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    assert_eq!(scope_of(&w, INPUT).as_deref(), Some("first"));
    let pinned = refs(&w, INPUT);
    let bytes = super::call(w.last, None, vec![store_ref("late", INPUT)]);
    w.last += 1;
    let stored = w.r.apply(w.last, &bytes);
    assert_eq!(
        why(&stored),
        "a value refers to a file that goes with its run"
    );
    assert_eq!(refs(&w, INPUT), pinned, "the count is as it was");
    assert!(
        w.r.machine.view().get(b"late".as_ref()).is_none(),
        "the call changed nothing"
    );
}

#[test]
fn a_released_run_holds_no_scope_to_release_again() {
    let mut w = World::new();
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    let _s = decide(&mut w, "first", "a", StepVerdict::Skipped);
    let end = end_ms(&w, "first");
    let _w = sweep(&mut w, end + DAY);
    assert!(w.r.machine.run_scope("first").is_none());
    let kept = pipeline(&w, "first").retention.unwrap().run_scopes;
    assert!(
        kept.is_empty(),
        "a released scope is not named again: {kept:?}"
    );
}

#[test]
fn a_start_whose_input_is_run_scoped_but_brings_no_scope_is_refused() {
    let mut w = World::new();
    let _a = granted_start(&mut w, "first", &["a"], &grant(&[INPUT]));
    assert_eq!(scope_of(&w, INPUT).as_deref(), Some("first"));
    let b = begin_retaining(&mut w, "second", &["a"], &["a"]);
    assert_eq!(why(&b), INPUT_NOT_HELD);
    assert_eq!(
        w.r.machine.run_scope("first").unwrap().holders,
        BTreeSet::from(["first".to_owned()]),
        "the refused start holds nothing"
    );
}

#[test]
fn a_compute_runs_output_taken_as_an_input_stays_the_apps() {
    let mut w = World::new();
    let signer = job_key(1);
    w.start("r1");
    let _at = w.assign("r1", &signer);
    let done = w.done("r1", &signer);
    let fin = w.finish(done);
    assert_eq!(fin.status, Status::Ok, "{fin:?}");
    assert_eq!(refs(&w, 1), 0, "an output nothing refers to");

    let mut entry = start_entry("second", &["a"]);
    entry.inputs = BTreeMap::from([("in".to_owned(), vec![fid(1)])]);
    entry.run_scope = Some(grant(&[1]));
    let b = retained_start(&mut w, entry, &["a"]);
    assert_eq!(b.status, Status::Ok, "{b:?}");
    assert_eq!(
        scope_of(&w, 1),
        None,
        "a run's output is not an upload to move"
    );
}
