//! A job's ticks: started from its budget, their command lists judged at apply alone, and every
//! broken rule failing the job with a fixed code and starting nothing.

use calimero_app_host::{MODULE_NOT_ALLOWED, MODULE_UNAVAILABLE};
use calimero_client::receipt::FileRef;
use serde_json::json;

use super::jobs::{
    call_stating, call_with, charging, person, seal_of, submission, submit_of, world, RUNNER_CAPS,
};
use super::runs::{job_key, leader, report, reported_as, signed_timeout, World, INPUT};
use super::*;
use crate::api::app_export::{classify, Row};
use crate::app::rows;
use crate::component::budget::Units;
use crate::component::job_deliveries::DeliveryFrom;
use crate::component::job_receipts::{SealedFile, Unready, FILE_DELIVERY};
use crate::component::job_ticks::*;
use crate::component::jobs::{
    copy_bytes, job_file_id, leader_pins, pin_for, Job, JobChange, JobPin, JobState, StepEnd,
    StepRow, StepStatus, Submission,
};
use crate::job_wire::{sign_report, FailReason, ReportStatus};
use crate::types::AppRecord;

pub(super) const T0: &str = "j0-1-0:t0";

/// A world where job `j1` was submitted by [`person`], with `max_usage` when set.
pub(super) fn submitted(max_usage: Option<Units>) -> World {
    submitted_in(world(), max_usage)
}

/// [`submitted`] in a world whose app has a compute component, so each run names its hash.
pub(super) fn submitted_with_component() -> World {
    let mut w = world();
    w.r.machine.state.component.head.compute_bundle = Some("12".repeat(32));
    submitted_in(w, None)
}

fn submitted_in(mut w: World, max_usage: Option<Units>) -> World {
    let s = Submission {
        max_usage,
        ..submission()
    };
    call_with(&mut w, person(), None, vec![submit_of("j0-1-0", s)]);
    w
}

pub(super) fn job(w: &World) -> Job {
    w.r.machine.job("j0-1-0").expect("no job")
}

/// A new attempt of `run` and its job node's signed done final with `result` and `outputs`, and
/// `log` when set.
pub(super) fn tick_final(
    w: &mut World,
    run: &str,
    result: &[u8],
    outputs: Vec<FileMark>,
    log: Option<&FileMark>,
) -> FinalEntry {
    let (a, digest) = w.assign_as_leader(run, &job_key(1));
    assert!(a.status == Status::Ok, "{a:?}");
    let n = u32::try_from(w.record(run).attempts.len()).unwrap();
    let mut rep = report(run, n, ReportStatus::Done, None, &outputs);
    rep.result = result.to_vec();
    rep.log = log.map(reported_as);
    FinalEntry {
        signature: Some(sign_report(&job_key(1), &digest, &rep).unwrap()),
        report: Some(rep),
        outputs,
        log: log.cloned(),
        result: Outcome::default(),
        ..w.done(run, &job_key(1))
    }
}

pub(super) fn end_done(w: &mut World, run: &str, result: &[u8], outputs: Vec<FileMark>) -> Applied {
    let entry = tick_final(w, run, result, outputs, None);
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
    a
}

pub(super) fn end_tick(w: &mut World, run: &str, list: &Value, outputs: Vec<FileMark>) {
    let _a = end_done(w, run, list.to_string().as_bytes(), outputs);
}

pub(super) fn file_mark(n: u8) -> FileMark {
    FileMark::fixture(n, 10 + u64::from(n))
}

/// Records an app run named `run`, as no entry could, so a job's run of that id cannot start.
fn plant_run(w: &mut World, run: &str) {
    w.start("planted");
    let c = &mut w.r.machine.state.component;
    let mut record = c.tables.runs().remove("planted").unwrap();
    record.run = run.to_owned();
    let _new = c.tables.runs().insert(run.to_owned(), record);
    let _was = c.head.active_runs.remove("planted");
    let _new = c.head.active_runs.insert(run.to_owned());
}

/// Rewrites job `j1`'s record, as no entry could, to set up a limit.
pub(super) fn edit_job(w: &mut World, edit: impl FnOnce(&mut Job)) {
    let mut j = job(w);
    edit(&mut j);
    let _old =
        w.r.machine
            .state
            .component
            .tables
            .jobs()
            .insert(j.id.clone(), j);
}

#[test]
fn tick_0_starts_at_submit_granted_from_the_jobs_budget() {
    let w = submitted(None);
    let j = job(&w);
    let tick = w.record(T0);
    assert_eq!(tick.method, "runner");
    assert_eq!(tick.inputs, std::slice::from_ref(&j.yaml));
    assert_eq!(tick.caps, RUNNER_CAPS);
    assert_eq!(
        tick.result_method, "",
        "no result method runs for a job's run"
    );
    assert_eq!(
        tick.owner, "",
        "each attempt names the owner when it is assigned"
    );
    assert_eq!(tick.job.as_deref(), Some("j0-1-0"));
    assert_eq!(
        serde_json::from_slice::<Value>(&tick.args.0).unwrap(),
        json!({ "tick": 0, "state": false, "steps": [] })
    );
    assert_eq!((j.ticks, j.runs), (1, 1));
    assert_eq!(j.budget.held, Units::of(RUNNER_CAPS));
    assert_eq!(w.r.machine.active_job_runs(), [T0]);
    assert!(
        w.active().is_empty(),
        "a job's run is never among the app's"
    );
}

#[test]
fn a_tick_is_granted_at_most_what_the_budget_has_left_and_none_fails_the_job() {
    let lower = Units {
        fuel: 30,
        wall_ms: 4_500,
    };
    let w = submitted(Some(lower));
    let caps = w.record(T0).caps;
    assert_eq!((caps.fuel, caps.wall_secs), (30, 4));

    let w = submitted(Some(Units {
        fuel: 30,
        wall_ms: 999,
    }));
    let j = job(&w);
    assert_eq!(j.state, JobState::Failed);
    assert_eq!(
        j.reason.as_deref(),
        Some(super::super::budget::BUDGET_EXHAUSTED)
    );
    assert!(w.r.machine.run_record(T0).is_none());
    assert!(w.r.machine.state.component.head.open_jobs.is_empty());
}

#[test]
fn a_tick_that_cannot_start_fails_the_job() {
    let mut w = world();
    plant_run(&mut w, T0);
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-1-0", submission())],
    );
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(TICK_NOT_STARTED))
    );
    assert!(
        w.record(T0).job.is_none(),
        "the run with that id is untouched"
    );
    assert!(w.r.machine.state.component.head.open_jobs.is_empty());
}

#[test]
fn a_job_run_is_outside_the_apps_active_cap_and_app_code_neither_lists_nor_cancels_it() {
    let mut w = world();
    for n in 0..calimero_app_host::MAX_ACTIVE_RUNS {
        w.start(&format!("r{n}"));
    }
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-1-0", submission())],
    );
    assert_eq!(w.active().len(), calimero_app_host::MAX_ACTIVE_RUNS);
    assert_eq!(
        w.r.machine.active_job_runs(),
        [T0],
        "it starts though the app's runs are full"
    );
    let listed = w.r.machine.runs_provider(None).active().unwrap();
    assert!(
        listed.iter().all(|r| r.run != T0),
        "the host never lists a job's run"
    );
    let a = w.call(Vec::new(), &[T0]);
    assert!(!a.conflict, "{a:?}");
    assert!(!w.record(T0).cancel_requested);
}

#[test]
fn a_step_run_is_outside_the_apps_active_cap_and_app_code_neither_lists_pages_nor_cancels_it() {
    let mut w = submitted(None);
    for n in 0..calimero_app_host::MAX_ACTIVE_RUNS {
        w.start(&format!("r{n}"));
    }
    end_tick(&mut w, T0, &starting("step"), Vec::new());
    let step = "j0-1-0:s0.0";
    assert!(
        w.r.machine.active_job_runs().iter().any(|r| r == step),
        "it starts though the app's runs are full"
    );
    let listed = w.r.machine.runs_provider(None).active().unwrap();
    assert!(
        listed.iter().all(|r| r.run != step),
        "the host never lists a step"
    );
    let (page, _) = w.r.machine.runs_page(100, None);
    assert!(page.iter().all(|r| r.run != step), "nor pages one");
    let a = w.call(Vec::new(), &[step]);
    assert!(!a.conflict, "{a:?}");
    let rec = w.record(step);
    assert!(!rec.cancel_requested && rec.result_method.is_empty());
}

#[test]
fn app_code_never_takes_a_run_id_a_job_uses() {
    let mut w = submitted(None);
    for run in ["j0-1-0:t1", "j0-1-0:s0.0"] {
        w.start(run);
        assert!(w.r.machine.run_record(run).is_none(), "the app took {run}");
    }
}

#[test]
fn the_apps_runs_page_leaves_out_a_jobs_runs() {
    let mut w = submitted(None);
    w.start("r1");
    let (page, next) = w.r.machine.runs_page(1, None);
    let runs: Vec<&str> = page.iter().map(|r| r.run.as_str()).collect();
    assert_eq!((runs, next), (vec!["r1"], None));
}

#[test]
fn a_finish_ends_the_job_and_settles_its_budget() {
    let mut w = submitted(None);
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": [{ "finish": {} }] }),
        Vec::new(),
    );
    let j = job(&w);
    assert_eq!((j.state, j.reason), (JobState::Finished, None));
    assert_eq!(j.budget.held, Units::default());
    assert_eq!(j.budget.used.fuel, 5, "what the job node reported");
    assert!(w.active().is_empty());
    assert!(w.r.machine.state.component.head.open_jobs.is_empty());
    assert_eq!(
        w.r.machine
            .runs_provider(None)
            .job("j0-1-0")
            .unwrap()
            .unwrap()
            .used
            .fuel,
        5
    );
}

#[test]
fn a_fail_ends_the_job_with_the_runners_reason() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [{ "fail": { "reason": "no rows" } }] });
    end_tick(&mut w, T0, &list, Vec::new());
    let j = job(&w);
    assert_eq!(j.state, JobState::Failed);
    assert_eq!(j.reason.as_deref(), Some("no rows"));
}

#[test]
fn a_jobs_ticks_never_advance_the_ids_app_code_draws() {
    let mut w = submitted(None);
    let before = w.r.machine.state.component.head.last_id;
    let list = json!({ "v": 1, "commands": [] });
    let mut entry = tick_final(&mut w, T0, list.to_string().as_bytes(), Vec::new(), None);
    entry.id_seq = 100;
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(job(&w).ticks, 2, "tick 1 started");
    assert_eq!(
        w.r.machine.state.component.head.last_id, before,
        "app code's next unique_id seq counts the job's tick finals"
    );
}

#[test]
fn a_tick_with_nothing_to_wait_on_starts_the_next_with_its_state() {
    let mut w = submitted(None);
    let state = file_mark(3);
    let list = json!({ "v": 1, "state": state.id, "commands": [] });
    end_tick(&mut w, T0, &list, vec![state.clone(), file_mark(4)]);

    let j = job(&w);
    let kept = job_file_id("j0-1-0", &state.id);
    assert_eq!(
        j.state_file.as_ref().map(|f| f.id.as_str()),
        Some(kept.as_str())
    );
    assert_eq!((j.ticks, j.runs), (2, 2));
    let next = w.record("j0-1-0:t1");
    assert_eq!(next.inputs, [j.yaml.clone(), j.state_file.clone().unwrap()]);
    assert_eq!(
        serde_json::from_slice::<Value>(&next.args.0).unwrap(),
        json!({ "tick": 1, "state": true, "steps": [] })
    );
    assert_eq!(
        j.budget.held,
        Units::of(RUNNER_CAPS),
        "only the running tick's grant"
    );
}

#[test]
fn a_ticks_outputs_are_the_jobs_own_files_and_never_the_apps() {
    let mut w = submitted(None);
    let (state, other) = (file_mark(3), file_mark(4));
    let list = json!({ "v": 1, "state": state.id, "commands": [] });
    end_tick(&mut w, T0, &list, vec![state.clone(), other.clone()]);
    let blobs = &w.r.machine.state.component.blobs.records;
    for mark in [&state, &other] {
        let app_file = parse_hex32(&mark.id).unwrap();
        assert!(!blobs.contains_key(&app_file), "no app file");
    }
    assert_eq!(seal_of(&w, &job_file_id("j0-1-0", &other.id)), (true, 1));
    assert_eq!(
        seal_of(&w, &job_file_id("j0-1-0", &state.id)),
        (true, 2),
        "pinned by the job and by the tick that reads it"
    );
}

#[test]
fn a_ticks_outputs_carry_its_origins_and_its_log_is_not_kept() {
    let mut w = submitted(None);
    let (f, log) = (file_mark(4), file_mark(9));
    let list = json!({ "v": 1, "commands": [] });
    let mut entry = tick_final(
        &mut w,
        T0,
        list.to_string().as_bytes(),
        vec![f.clone()],
        Some(&log),
    );
    entry.origins.sources = vec!["a".to_owned()];
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
    let blobs = &w.r.machine.state.component.blobs.records;
    let kept = &blobs[&parse_hex32(&job_file_id("j0-1-0", &f.id)).unwrap()];
    assert_eq!(kept.file.sources, ["a"]);
    assert!(
        !blobs.contains_key(&parse_hex32(&log.id).unwrap()),
        "the runner's log"
    );
    assert!(w.record(T0).log.is_none());
}

#[test]
fn a_job_run_reads_only_the_jobs_own_held_files() {
    let mut w = submitted(None);
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-2-0", submission())],
    );
    let (j1, j2) = (job(&w), w.r.machine.job("j0-2-0").unwrap());
    let m = &w.r.machine;
    assert!(m.holds_job_files("j0-1-0", std::slice::from_ref(&j1.yaml)));
    assert!(
        !m.holds_job_files("j0-1-0", std::slice::from_ref(&j2.yaml)),
        "another job's"
    );
    let app_file = RunInputRef {
        id: fid(INPUT),
        ..j1.yaml.clone()
    };
    assert!(
        !m.holds_job_files("j0-1-0", &[app_file]),
        "the app's own file"
    );
}

#[test]
fn a_tick_that_does_not_end_done_fails_the_job() {
    let mut w = submitted(None);
    let a = w.assign(T0, &job_key(1));
    assert!(a.status == Status::Ok, "{a:?}");
    let timeout = signed_timeout(&w, T0, &job_key(1));
    let a = w.finish(timeout);
    assert!(a.status == Status::Ok, "{a:?}");
    let j = job(&w);
    assert_eq!(j.state, JobState::Failed);
    assert_eq!(j.reason.as_deref(), Some(RUNNER_FAILED));
    assert_eq!(j.budget.held, Units::default());
}

#[test]
fn a_broken_command_list_fails_the_job_and_starts_nothing() {
    let mut w = submitted(None);
    let f = file_mark(4);
    let _a = end_done(
        &mut w,
        T0,
        br#"{"v":1,"commands":[{"start":{"step":"a.b","method":"step"}}]}"#,
        vec![f],
    );
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(BAD_COMMANDS))
    );
    assert!(w.r.machine.job_steps("j0-1-0", 0).is_empty());
    assert!(w.r.machine.run_record("j0-1-0:t1").is_none());
    assert!(w.r.machine.state.component.head.open_jobs.is_empty());
}

#[test]
fn a_ticks_starts_run_as_the_jobs_steps_and_its_delivers_are_queued() {
    let mut w = submitted(None);
    let f = file_mark(4);
    let list = json!({ "v": 1, "commands": [
        { "start": { "step": "a", "method": "step", "args": { "k": 1 }, "inputs": [f.id] } },
        { "deliver": { "file": f.id, "name": "report.csv" } },
    ] });
    end_tick(&mut w, T0, &list, vec![f.clone()]);
    let j = job(&w);
    assert_eq!((j.state, j.runs, j.open_steps), (JobState::Running, 2, 1));
    let step = StepRow {
        job: "j0-1-0".into(),
        step: "a".into(),
        method: "step".into(),
        run: "j0-1-0:s0.0".into(),
        end: None,
        fail_fast: None,
    };
    assert_eq!(w.r.machine.job_steps("j0-1-0", 0), [step]);
    let run = w.record("j0-1-0:s0.0");
    assert_eq!(
        (run.method.as_str(), run.job.as_deref(), run.owner.as_str()),
        ("step", Some("j0-1-0"), "")
    );
    assert_eq!(run.args.0, br#"{"k":1}"#);
    assert_eq!(run.inputs[0].id, job_file_id("j0-1-0", &f.id));
    assert_eq!(run.compute_bundle, j.compute_bundle);
    assert_eq!((run.caps, run.result_method.as_str()), (RUNNER_CAPS, ""));
    assert_eq!(j.budget.held, Units::of(RUNNER_CAPS), "the step's grant");
    let delivered = w.r.machine.job_deliveries("j0-1-0");
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].name, "report.csv");
    assert_eq!(
        w.r.machine.active_job_runs(),
        ["j0-1-0:s0.0"],
        "the job waits on its step"
    );
}

/// Ends tick 0 of a job with fuel `max` (a tick spends 5) starting `steps` of method `step`.
fn steps_granted(max: u64, steps: &[&str]) -> World {
    let mut w = submitted(Some(Units {
        fuel: max,
        wall_ms: 600_000,
    }));
    let starts: Vec<Value> = (steps.iter())
        .map(|s| json!({ "start": { "step": s, "method": "step" } }))
        .collect();
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": starts }),
        Vec::new(),
    );
    w
}

#[test]
fn a_ticks_steps_are_granted_in_start_order_and_leave_the_next_ticks_reserve() {
    // 350 left after tick 0, 100 kept for the next tick: 100, 100, 50, then nothing.
    let w = steps_granted(355, &["a", "b", "c", "d"]);
    let fuel = |run: &str| w.record(run).caps.fuel;
    assert_eq!(
        (
            fuel("j0-1-0:s0.0"),
            fuel("j0-1-0:s0.1"),
            fuel("j0-1-0:s0.2")
        ),
        (100, 100, 50)
    );
    assert!(w.r.machine.run_record("j0-1-0:s0.3").is_none());
    let j = job(&w);
    assert_eq!((j.open_steps, j.runs), (3, 5));
    assert_eq!(
        j.budget.left().fuel,
        RUNNER_CAPS.fuel,
        "the reserve is kept"
    );
    let rows = w.r.machine.job_steps("j0-1-0", 0);
    assert_eq!(rows.len(), 4);
    assert!(rows[..3].iter().all(|r| r.end.is_none()), "{rows:?}");
    let refused = StepEnd {
        status: StepStatus::Failed,
        reason: Some(STEP_BUDGET.into()),
        outputs: Vec::new(),
    };
    assert_eq!(rows[3].end.as_ref(), Some(&refused));
}

#[test]
fn a_budget_with_no_room_past_the_reserve_starts_no_step_and_runs_the_next_tick() {
    let w = steps_granted(105, &["a"]);
    assert!(w.r.machine.run_record("j0-1-0:s0.0").is_none());
    assert_eq!(
        args_of(&w, "j0-1-0:t1")["steps"],
        json!([{ "status": "failed", "reason": STEP_BUDGET, "outputs": [] }])
    );
    let j = job(&w);
    assert_eq!((j.state, j.open_steps), (JobState::Running, 0));
    assert_eq!(
        w.r.machine.active_job_runs(),
        ["j0-1-0:t1"],
        "the reserve runs the next tick"
    );
}

#[test]
fn a_step_that_cannot_start_fails_the_job() {
    let mut w = submitted(None);
    plant_run(&mut w, "j0-1-0:s0.0");
    end_tick(&mut w, T0, &starting("step"), Vec::new());
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(STEP_NOT_STARTED))
    );
}

#[test]
fn a_job_starts_at_most_its_run_cap_ticks_and_steps_together() {
    let empty = json!({ "v": 1, "commands": [] });
    for (runs, next_starts) in [(MAX_JOB_RUNS - 1, true), (MAX_JOB_RUNS, false)] {
        let mut w = submitted(None);
        edit_job(&mut w, |j| j.runs = runs);
        end_tick(&mut w, T0, &empty, Vec::new());
        let j = job(&w);
        assert_eq!(
            w.r.machine.run_record("j0-1-0:t1").is_some(),
            next_starts,
            "{runs}"
        );
        if !next_starts {
            assert_eq!(j.reason.as_deref(), Some(TOO_MANY_RUNS));
        }
    }
    let f = file_mark(4);
    let start =
        |step: &str| json!({ "start": { "step": step, "method": "step", "inputs": [f.id] } });
    let mut w = submitted(None);
    edit_job(&mut w, |j| j.runs = MAX_JOB_RUNS - 1);
    let list = json!({ "v": 1, "commands": [start("a"), start("b")] });
    end_tick(&mut w, T0, &list, vec![f.clone()]);
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(TOO_MANY_RUNS))
    );
    assert!(w.r.machine.job_steps("j0-1-0", 0).is_empty());
}

#[test]
fn a_steps_retry_never_spends_the_next_ticks_reserve() {
    // 200 left after tick 0: the step takes 100 and the next tick's 100 stays.
    let mut w = steps_granted(205, &["a"]);
    let step = "j0-1-0:s0.0";
    let _a = w.assign(step, &job_key(1));
    let rec = w.record(step);
    assert!(
        !w.r.machine.job_affords_attempt(&rec),
        "a retry would spend the reserve"
    );
    let _a = w.assign(step, &job_key(2));
    assert_eq!(w.record(step).attempts.len(), 1, "a retry took the reserve");
    assert_eq!(job(&w).budget.left().fuel, RUNNER_CAPS.fuel);
}

#[test]
fn a_ticks_retry_holds_another_grant_only_when_the_budget_has_it() {
    for (fuel, retried) in [(150, false), (200, true)] {
        let mut w = submitted(Some(Units {
            fuel,
            wall_ms: 60_000,
        }));
        let _a = w.assign(T0, &job_key(1));
        let rec = w.record(T0);
        assert_eq!(w.r.machine.job_affords_attempt(&rec), retried, "{fuel}");
        let a = w.assign(T0, &job_key(2));
        assert_eq!(w.record(T0).attempts.len() == 2, retried, "{fuel}: {a:?}");
        let held = Units::of(RUNNER_CAPS).times(if retried { 2 } else { 1 });
        assert_eq!(job(&w).budget.held, held, "{fuel}");
    }
}

/// Judges `list` as tick 0's of a job whose files are `f<n>` content ids, its outputs `outputs`.
fn judge(job: &Job, list: &Value, outputs: &[FileMark]) -> Result<Tick, &'static str> {
    judge_pinned(job, list, outputs, &[])
}

/// [`judge`], with `pins` as the leader's for the tick.
fn judge_pinned(
    job: &Job,
    list: &Value,
    outputs: &[FileMark],
    pins: &[JobPin],
) -> Result<Tick, &'static str> {
    judge_held(job, &[], list, outputs, pins)
}

/// [`judge_pinned`] for a job that pinned `held`.
fn judge_held(
    job: &Job,
    held: &[JobPin],
    list: &Value,
    outputs: &[FileMark],
    pins: &[JobPin],
) -> Result<Tick, &'static str> {
    judge_commands(
        list.to_string().as_bytes(),
        job,
        held,
        0,
        Received {
            outputs,
            ..Received::default()
        },
        pins,
        |cid| {
            cid.starts_with('f').then(|| RunInputRef {
                id: job_file_id(&job.id, cid),
                size: 1,
                sha256: "00".repeat(32),
            })
        },
    )
}

fn submitted_job() -> Job {
    job(&submitted(None))
}

fn start(step: &str, inputs: &[String]) -> Value {
    json!({ "start": { "step": step, "method": "step", "inputs": inputs } })
}

#[test]
fn a_command_list_that_breaks_a_rule_is_refused_with_its_code() {
    let j = submitted_job();
    let long = |n: usize| "x".repeat(n);
    let many = |n: usize, f: &dyn Fn(usize) -> Value| (0..n).map(f).collect::<Vec<_>>();
    let deliver = |name: &str| json!({ "deliver": { "file": "f1", "name": name } });
    let fail = |reason: &str| json!({ "fail": { "reason": reason } });
    let cases: Vec<(&str, Value)> = vec![
        ("v 2", json!({ "v": 2, "commands": [] })),
        ("unknown field", json!({ "v": 1, "commands": [], "x": 1 })),
        (
            "unknown command",
            json!({ "v": 1, "commands": [{ "stop": {} }] }),
        ),
        ("no commands", json!({ "v": 1 })),
        (
            "state not an output",
            json!({ "v": 1, "state": "f1", "commands": [] }),
        ),
        (
            "too many starts",
            json!({ "v": 1, "commands": many(MAX_TICK_STARTS + 1, &|n| start(&format!("s{n}"), &[])) }),
        ),
        (
            "too many delivers",
            json!({ "v": 1, "commands": many(MAX_TICK_DELIVERS + 1, &|n| deliver(&format!("d{n}"))) }),
        ),
        (
            "empty step",
            json!({ "v": 1, "commands": [start("", &[])] }),
        ),
        (
            "long step",
            json!({ "v": 1, "commands": [start(&long(MAX_STEP_NAME_BYTES + 1), &[])] }),
        ),
        (
            "dot step",
            json!({ "v": 1, "commands": [start("a.b", &[])] }),
        ),
        (
            "slash step",
            json!({ "v": 1, "commands": [start("a/b", &[])] }),
        ),
        (
            "step twice",
            json!({ "v": 1, "commands": [start("a", &[]), start("a", &[])] }),
        ),
        (
            "no such method",
            json!({ "v": 1, "commands": [{ "start": { "step": "a", "method": "other" } }] }),
        ),
        (
            "package method",
            json!({ "v": 1, "commands": [{ "start": { "step": "a", "method": "p@h:step" } }] }),
        ),
        (
            "too many inputs",
            json!({ "v": 1, "commands": [start("a", &files(calimero_app_host::MAX_RUN_INPUTS + 1))] }),
        ),
        (
            "input twice",
            json!({ "v": 1, "commands": [start("a", &["f1".into(), "f1".into()])] }),
        ),
        (
            "input no job file",
            json!({ "v": 1, "commands": [start("a", &["g1".into()])] }),
        ),
        (
            "deliver no job file",
            json!({ "v": 1, "commands": [{ "deliver": { "file": "g1", "name": "n" } }] }),
        ),
        ("empty name", json!({ "v": 1, "commands": [deliver("")] })),
        (
            "long name",
            json!({ "v": 1, "commands": [deliver(&long(MAX_DELIVER_NAME_BYTES + 1))] }),
        ),
        (
            "slash name",
            json!({ "v": 1, "commands": [deliver("a/b")] }),
        ),
        ("nul name", json!({ "v": 1, "commands": [deliver("a\0b")] })),
        (
            "after finish",
            json!({ "v": 1, "commands": [{ "finish": {} }, deliver("a")] }),
        ),
        (
            "two ends",
            json!({ "v": 1, "commands": [{ "finish": {} }, fail("x")] }),
        ),
        (
            "finish with a start",
            json!({ "v": 1, "commands": [start("a", &[]), { "finish": {} }] }),
        ),
        (
            "fail with a start",
            json!({ "v": 1, "commands": [start("a", &[]), fail("x")] }),
        ),
        ("empty reason", json!({ "v": 1, "commands": [fail("")] })),
        (
            "long reason",
            json!({ "v": 1, "commands": [fail(&long(MAX_FAIL_REASON_BYTES + 1))] }),
        ),
        (
            "unprintable reason",
            json!({ "v": 1, "commands": [fail("a\nb")] }),
        ),
        (
            "non-ascii reason",
            json!({ "v": 1, "commands": [fail("caf\u{e9}")] }),
        ),
        ("zero fuel limit", limited(json!({ "fuel": 0 }))),
        ("zero memory limit", limited(json!({ "memoryMib": 0 }))),
        (
            "wall limit under a second",
            limited(json!({ "wallMs": 999 })),
        ),
        ("unknown limit", limited(json!({ "cpu": 1 }))),
        ("empty fail-fast group", grouped("")),
        ("dot fail-fast group", grouped("a.b")),
        (
            "long fail-fast group",
            grouped(&long(MAX_STEP_NAME_BYTES + 1)),
        ),
    ];
    for (case, list) in cases {
        assert_eq!(judge(&j, &list, &[]), Err(BAD_COMMANDS), "{case}");
    }
}

/// A command list of one start in fail-fast group `group`.
fn grouped(group: &str) -> Value {
    json!({ "v": 1, "commands": [{ "start": { "step": "a", "method": "step", "failFast": group } }] })
}

/// Tick 0 of a job starting a step per `(name, fail-fast group)`, in order.
fn fail_fast_steps(steps: &[(&str, Option<&str>)]) -> World {
    let mut w = submitted(None);
    let starts: Vec<Value> = (steps.iter())
        .map(|(step, group)| {
            let mut start = json!({ "step": step, "method": "step" });
            if let Some(group) = group {
                start["failFast"] = json!(group);
            }
            json!({ "start": start })
        })
        .collect();
    end_tick(&mut w, T0, &json!({ "v": 1, "commands": starts }), vec![]);
    w
}

fn fail_step(w: &mut World, run: &str) {
    let entry = list_failing(w, run, "");
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
}

fn stopping(w: &World, run: &str) -> bool {
    w.record(run).cancel_requested
}

#[test]
fn a_failing_step_stops_the_other_running_steps_of_its_fail_fast_group() {
    let mut w = fail_fast_steps(&[("a", Some("g")), ("b", Some("g")), ("c", Some("g"))]);
    fail_step(&mut w, "j0-1-0:s0.0");
    assert!(stopping(&w, "j0-1-0:s0.1") && stopping(&w, "j0-1-0:s0.2"));
    for run in ["j0-1-0:s0.1", "j0-1-0:s0.2"] {
        let a = w.finish(leader(&w, run, FinalOutcome::Cancelled));
        assert!(a.status == Status::Ok, "{a:?}");
    }
    let statuses: Vec<Value> = (args_of(&w, "j0-1-0:t1")["steps"].as_array().unwrap().iter())
        .map(|s| s["status"].clone())
        .collect();
    assert_eq!(
        statuses,
        [json!("failed"), json!("cancelled"), json!("cancelled")]
    );
}

#[test]
fn a_failing_step_outside_a_fail_fast_group_stops_no_other_step() {
    let mut w = fail_fast_steps(&[("a", None), ("b", None)]);
    fail_step(&mut w, "j0-1-0:s0.0");
    assert!(!stopping(&w, "j0-1-0:s0.1"));
    let mut w = fail_fast_steps(&[("a", Some("g")), ("b", None)]);
    fail_step(&mut w, "j0-1-0:s0.0");
    assert!(!stopping(&w, "j0-1-0:s0.1"), "b is in no group");
}

#[test]
fn a_step_the_budget_cannot_start_stops_its_fail_fast_group() {
    // 200 left after tick 0, 100 kept for the next tick: a gets 100, b nothing.
    let mut w = submitted(Some(Units {
        fuel: 205,
        wall_ms: 600_000,
    }));
    let start =
        |step: &str| json!({ "start": { "step": step, "method": "step", "failFast": "g" } });
    let list = json!({ "v": 1, "commands": [start("a"), start("b")] });
    end_tick(&mut w, T0, &list, Vec::new());
    assert!(w.r.machine.run_record("j0-1-0:s0.1").is_none());
    assert!(stopping(&w, "j0-1-0:s0.0"));
}

#[test]
fn a_done_step_past_the_kept_outputs_bound_stops_its_fail_fast_group() {
    let mut w = fail_fast_steps(&[("a", Some("g")), ("b", Some("g"))]);
    edit_job(&mut w, |j| j.kept_outputs = MAX_JOB_KEPT_OUTPUTS as u32);
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", vec![mark(1)]);
    assert!(stopping(&w, "j0-1-0:s0.1"), "a ended tooManyOutputs");
}

#[test]
fn a_failure_stops_none_of_another_groups_steps() {
    let mut w = fail_fast_steps(&[("a", Some("g")), ("b", Some("h")), ("c", Some("g"))]);
    fail_step(&mut w, "j0-1-0:s0.0");
    assert!(stopping(&w, "j0-1-0:s0.2"));
    assert!(!stopping(&w, "j0-1-0:s0.1"));
}

/// A command list of one start of `step` limited by `limits`.
fn limited(limits: Value) -> Value {
    json!({ "v": 1, "commands": [{ "start": { "step": "a", "method": "step", "limits": limits } }] })
}

#[test]
fn a_starts_limits_cut_its_steps_caps_and_what_the_budget_grants_it() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [
        { "start": { "step": "a", "method": "step",
            "limits": { "fuel": 7, "wallMs": 2_500, "memoryMib": 16 } } },
        { "start": { "step": "b", "method": "step",
            "limits": { "fuel": u64::MAX, "wallMs": u64::MAX, "memoryMib": u32::MAX } } },
        { "start": { "step": "c", "method": "step", "limits": { "fuel": 9 } } },
    ] });
    end_tick(&mut w, T0, &list, vec![]);
    let cut = RunCaps {
        fuel: 7,
        memory_mib: 16,
        wall_secs: 2,
    };
    assert_eq!(
        w.record("j0-1-0:s0.0").caps,
        cut,
        "a wall limit rounds down to whole seconds"
    );
    assert_eq!(
        w.record("j0-1-0:s0.1").caps,
        RUNNER_CAPS,
        "limits above the method's caps change nothing"
    );
    assert_eq!(
        w.record("j0-1-0:s0.2").caps,
        RunCaps {
            fuel: 9,
            ..RUNNER_CAPS
        }
    );
    let held = Units::of(cut)
        .plus(Units::of(RUNNER_CAPS))
        .plus(Units::of(RunCaps {
            fuel: 9,
            ..RUNNER_CAPS
        }));
    assert_eq!(
        job(&w).budget.held,
        held,
        "the steps' grants, cut to their limits"
    );
}

fn files(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("f{i}")).collect()
}

/// A step's args are kept as JSON the node writes, which can outgrow what the runner wrote
/// (`1E2` is `100.0`), so they are measured again.
#[test]
fn a_steps_args_past_their_limit_once_written_are_refused() {
    let j = submitted_job();
    let args = |n: usize| format!("[{}]", vec!["1E2"; n].join(","));
    let list = |n: usize| {
        format!(
            r#"{{"v":1,"commands":[{{"start":{{"step":"a","method":"step","args":{}}}}}]}}"#,
            args(n)
        )
    };
    let n = 15_000;
    assert!(list(n).len() <= calimero_app_host::MAX_COMPUTE_RESULT_BYTES);
    let judged = judge_commands(
        list(n).as_bytes(),
        &j,
        &[],
        0,
        Received::default(),
        &[],
        |_| None,
    );
    assert_eq!(judged, Err(BAD_COMMANDS));
    let fits = judge_commands(
        list(10_000).as_bytes(),
        &j,
        &[],
        0,
        Received::default(),
        &[],
        |_| None,
    )
    .unwrap();
    assert!(fits.starts[0].args.0.len() <= calimero_app_host::MAX_COMPUTE_ARGS_BYTES);
}

#[test]
fn a_command_list_at_each_limit_is_followed() {
    let j = submitted_job();
    let outputs = [FileMark::fixture(1, 1)];
    let list = json!({ "v": 1, "state": outputs[0].id, "commands": [
        { "start": { "step": "x".repeat(MAX_STEP_NAME_BYTES), "method": "step", "args": { "k": 1 }, "inputs": ["f1"] } },
        { "deliver": { "file": "f2", "name": "n".repeat(MAX_DELIVER_NAME_BYTES) } },
    ] });
    let judged = judge_commands(
        list.to_string().as_bytes(),
        &j,
        &[],
        0,
        Received {
            outputs: &outputs,
            ..Received::default()
        },
        &[],
        |cid| {
            (cid.starts_with('f') || cid == outputs[0].id).then(|| RunInputRef {
                id: job_file_id(&j.id, cid),
                size: 1,
                sha256: "00".repeat(32),
            })
        },
    )
    .unwrap();
    assert_eq!(
        judged.state.unwrap().id,
        job_file_id("j0-1-0", &outputs[0].id)
    );
    assert_eq!(judged.starts[0].run, "j0-1-0:s0.0");
    assert_eq!(judged.starts[0].step, "x".repeat(MAX_STEP_NAME_BYTES));
    assert_eq!(judged.delivers.len(), 1);
    assert_eq!(judged.end, None);

    let reason = "~".repeat(MAX_FAIL_REASON_BYTES);
    let fail = json!({ "v": 1, "commands": [{ "fail": { "reason": reason } }] });
    assert_eq!(judge(&j, &fail, &[]).unwrap().end, Some(Err(reason)));
    let finish = json!({ "v": 1, "commands": [{ "deliver": { "file": "f1", "name": "a" } }, { "finish": {} }] });
    assert_eq!(judge(&j, &finish, &[]).unwrap().end, Some(Ok(())));
}

#[test]
fn a_tick_looks_up_at_most_its_limit_of_job_files() {
    let j = submitted_job();
    let per = calimero_app_host::MAX_RUN_INPUTS;
    let inputs = files(per);
    let list = |starts: usize| {
        let commands: Vec<Value> = (0..starts)
            .map(|s| start(&format!("s{s}"), &inputs))
            .collect();
        json!({ "v": 1, "commands": commands })
    };
    let at = MAX_TICK_LOOKUPS / per;
    assert!(judge(&j, &list(at), &[]).is_ok());
    assert_eq!(judge(&j, &list(at + 1), &[]), Err(BAD_COMMANDS));
}

#[test]
fn a_job_delivers_at_most_its_limit_of_files() {
    let mut j = submitted_job();
    let one = json!({ "v": 1, "commands": [{ "deliver": { "file": "f1", "name": "a" } }] });
    j.delivery_count = u32::try_from(MAX_JOB_DELIVERIES).unwrap() - 1;
    assert!(judge(&j, &one, &[]).is_ok());
    j.delivery_count += 1;
    assert_eq!(judge(&j, &one, &[]), Err(BAD_COMMANDS));
}

/// The bytes of every row of the app group's state an export keeps: the node's tables, the
/// files' records, the app's storage and idempotency rows, and the head.
fn exported(w: &World, all: bool) -> Vec<u8> {
    let state = w.r.engine.group_state(5);
    let mut out = state.get(rows::HEAD).unwrap_or_default();
    for tag in [rows::TABLES, rows::CBLOB, rows::CKV, rows::CIDEM] {
        let keep = |key: &[u8], value: &[u8]| {
            let row = calimero_log::PortableRow::Hidden {
                tag,
                key: key.to_vec(),
                value: value.to_vec(),
            };
            all || !matches!(classify(&row).unwrap(), Row::Skip)
        };
        state
            .scan_hidden(tag, |key, value| {
                if keep(key, value) {
                    out.extend(key);
                    out.extend(value);
                }
                Ok(true)
            })
            .unwrap();
    }
    out
}

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes.windows(text.len()).any(|w| w == text.as_bytes())
}

#[test]
fn an_export_carries_nothing_a_runner_wrote() {
    let mut w = submitted(None);
    let f = file_mark(4);
    let list = json!({ "v": 1, "commands": [
        { "start": { "step": "secretstep", "method": "step", "args": { "k": "SECRET-ARGS" } } },
        { "deliver": { "file": f.id, "name": "SECRET-NAME" } },
    ] });
    end_tick(&mut w, T0, &list, vec![f]);
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-2-0", submission())],
    );
    let failed = list_failing(&mut w, "j0-2-0:t0", "SECRET-MESSAGE");
    let a = w.finish(failed);
    assert!(a.status == Status::Ok, "{a:?}");
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-3-0", submission())],
    );
    let fail = json!({ "v": 1, "commands": [{ "fail": { "reason": "SECRET-REASON" } }] });
    end_tick(&mut w, "j0-3-0:t0", &fail, Vec::new());

    let state = exported(&w, true);
    for text in ["secretstep", "SECRET-ARGS", "SECRET-NAME", "SECRET-REASON"] {
        assert!(holds(&state, text), "the state keeps {text}");
    }
    let export = exported(&w, false);
    for text in [
        "secretstep",
        "SECRET-ARGS",
        "SECRET-NAME",
        "SECRET-REASON",
        "SECRET-MESSAGE",
    ] {
        assert!(!holds(&export, text), "the export carries {text}");
    }
    assert!(
        holds(&state, "SECRET-MESSAGE"),
        "a run's message is kept for its receipt, whose report signs it"
    );
}

/// A new attempt of `run` and its job node's signed app-error final with `message`.
pub(super) fn list_failing(w: &mut World, run: &str, message: &str) -> FinalEntry {
    let (a, digest) = w.assign_as_leader(run, &job_key(1));
    assert!(a.status == Status::Ok, "{a:?}");
    let n = u32::try_from(w.record(run).attempts.len()).unwrap();
    let mut rep = report(
        run,
        n,
        ReportStatus::Failed,
        Some(FailReason::AppError),
        &[],
    );
    rep.message = message.to_owned();
    FinalEntry {
        signature: Some(sign_report(&job_key(1), &digest, &rep).unwrap()),
        usage: rep.usage,
        report: Some(rep),
        ..leader(
            w,
            run,
            FinalOutcome::Failed {
                reason: FailedReason::AppError,
            },
        )
    }
}

const PKG: &str = "pkg@1.0.0:drive";

/// `pkg@1.0.0` pinned at the compute component `<n>` repeated.
fn pin(n: u8) -> JobPin {
    JobPin {
        package: "pkg".into(),
        version: "1.0.0".into(),
        refused: false,
        by_org: false,
        compute: format!("{n:02x}").repeat(32),
        methods: [("drive".to_owned(), RUNNER_CAPS)].into_iter().collect(),
    }
}

fn other(n: u8) -> JobPin {
    JobPin {
        package: "other".into(),
        version: "2.0.0".into(),
        ..pin(n)
    }
}

fn refused(p: JobPin) -> JobPin {
    JobPin {
        refused: true,
        compute: String::new(),
        methods: BTreeMap::new(),
        ..p
    }
}

/// A submit of job `j1` with the runner `runner` and the leader's `modules`.
fn submit_pinned(w: &mut World, runner: &str, modules: Vec<JobPin>) {
    let s = Submission {
        runner: runner.into(),
        ..submission()
    };
    let JobChange::Submit {
        job,
        submission,
        methods,
        release,
        owner,
        ..
    } = submit_of("j0-1-0", s)
    else {
        unreachable!()
    };
    let change = JobChange::Submit {
        job,
        submission,
        methods,
        release,
        owner,
        modules,
        charged: 0,
    };
    call_with(w, person(), None, vec![change]);
}

fn starting(method: &str) -> Value {
    json!({ "v": 1, "commands": [{ "start": { "step": "a", "method": method } }] })
}

/// Ends `run` done with `list` as its result and `pins` as the leader resolved them.
fn end_pinned(w: &mut World, run: &str, list: &Value, pins: Vec<JobPin>) {
    let entry = FinalEntry {
        pins,
        ..tick_final(w, run, list.to_string().as_bytes(), Vec::new(), None)
    };
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
}

#[test]
fn a_package_runner_runs_the_release_pinned_at_submit() {
    let mut w = world();
    submit_pinned(&mut w, PKG, vec![pin(0xaa)]);
    let tick = w.record(T0);
    assert_eq!(tick.method, "drive");
    assert_eq!(tick.compute_bundle, Some("aa".repeat(32)));
    assert_eq!(tick.caps, RUNNER_CAPS);
    assert_eq!(w.r.machine.job_pins("j0-1-0"), [pin(0xaa)]);
}

#[test]
fn a_submit_without_its_runners_pin_alone_is_dropped() {
    let unfit = |edit: fn(&mut JobPin)| {
        let mut p = pin(0xaa);
        edit(&mut p);
        p
    };
    let cases = [
        (PKG, vec![]),
        (PKG, vec![refused(pin(0))]),
        (PKG, vec![pin(0xaa), other(0xbb)]),
        (PKG, vec![other(0xbb)]),
        (PKG, vec![unfit(|p| p.compute = "ab".into())]),
        (PKG, vec![unfit(|p| p.methods.clear())]),
        (PKG, vec![unfit(|p| p.version = "1.0".into())]),
        ("pkg@1.0.0:other", vec![pin(0xaa)]),
        ("runner", vec![pin(0xaa)]),
    ];
    for (runner, modules) in cases {
        let mut w = world();
        submit_pinned(&mut w, runner, modules.clone());
        assert!(w.r.machine.job("j0-1-0").is_none(), "{runner} {modules:?}");
    }
}

#[test]
fn a_pin_holds_for_the_jobs_life_and_a_new_one_for_its_release_is_refused() {
    let mut w = world();
    submit_pinned(&mut w, PKG, vec![pin(0xaa)]);
    // A leader whose store now resolves `pkg@1.0.0` to other bytes pins it again.
    end_pinned(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": [] }),
        vec![pin(0xbb)],
    );
    assert_eq!(w.r.machine.job_pins("j0-1-0"), [pin(0xaa)]);
    assert_eq!(w.record("j0-1-0:t1").compute_bundle, Some("aa".repeat(32)));

    end_pinned(&mut w, "j0-1-0:t1", &starting(PKG), vec![pin(0xbb)]);
    assert_eq!(job(&w).state, JobState::Running);
    assert_eq!(w.r.machine.job_pins("j0-1-0"), [pin(0xaa)]);
    let step = w.record("j0-1-0:s1.0");
    assert_eq!((step.method.as_str(), step.caps), ("drive", RUNNER_CAPS));
    assert_eq!(step.compute_bundle, Some("aa".repeat(32)));
}

#[test]
fn a_ticks_new_pin_is_taken_only_from_a_list_that_obeys_every_rule() {
    let j = submitted_job();
    let named = starting("other@2.0.0:drive");
    let taken = judge_pinned(&j, &named, &[], &[other(0xcc)]).unwrap();
    assert_eq!(taken.pins, [other(0xcc)]);

    let mut unfit = other(0xcc);
    unfit.compute = "00".into();
    for pins in [
        vec![other(0xcc), pin(0xaa)],
        vec![other(0xcc), other(0xdd)],
        vec![unfit],
    ] {
        assert_eq!(
            judge_pinned(&j, &named, &[], &pins),
            Err(MODULE_UNAVAILABLE),
            "{pins:?}"
        );
    }
    let full: Vec<JobPin> = (0..calimero_app_host::MAX_JOB_MODULES)
        .map(|n| JobPin {
            package: format!("p{n}"),
            ..pin(1)
        })
        .collect();
    assert_eq!(
        judge_held(&j, &full, &named, &[], &[other(0xcc)]),
        Err(MODULE_UNAVAILABLE)
    );
    assert_eq!(
        judge_pinned(&j, &starting("other@2.0.0:nope"), &[], &[other(0xcc)]),
        Err(BAD_COMMANDS)
    );
}

/// A system state where the app `a`, owned by alice, runs `app@1.0.0` private to `o1`, and
/// `other@2.0.0` ships a compute component at `visibility`; `installed` false leaves it out.
fn packages(visibility: &str, installed: bool) -> (crate::system::SystemState, AppRecord) {
    let mut s = crate::system::SystemState::default();
    let release = |version: &str, visibility: &str, orgs: &[&str]| {
        json!({
            "version": version, "mpk": "m", "mpkSize": 1, "source": "upload", "services": {},
            "installedBy": "bob", "installedAt": 1, "visibility": visibility, "orgs": orgs,
            "compute": { "": "cc".repeat(32) },
            "computeMethods": { "drive": { "fuel": 100, "memoryMib": 64, "wallSecs": 10 } },
        })
    };
    let record = |name: &str, signer: &str, v: Value| {
        serde_json::from_value::<crate::system::PackageRecord>(json!({
            "name": name, "signerId": signer, "owner": "bob",
            "versions": { v["version"].as_str().unwrap(): v },
        }))
        .unwrap()
    };
    let app_release = record("app", "did:key:a", release("1.0.0", "private", &["o1"]));
    let _prev = s.packages.records.insert("app".into(), app_release);
    if installed {
        let r = record("other", "did:key:o", release("2.0.0", visibility, &["o2"]));
        let _prev = s.packages.records.insert("other".into(), r);
    }
    let app = serde_json::from_value(json!({
        "appId": "a", "name": "a", "group": 5, "bundle": "b", "owner": "alice", "org": "o1",
        "replicas": [1], "createdAt": 1, "release": { "package": "app", "version": "1.0.0" },
    }))
    .unwrap();
    (s, app)
}

#[test]
fn a_leader_pins_what_the_app_may_use_and_refuses_the_rest() {
    let (s, app) = packages("public", true);
    let public = pin_for(&s, &app, None, &Default::default(), "other", "2.0.0").unwrap();
    assert!(
        !public.refused && public.compute == "cc".repeat(32),
        "{public:?}"
    );
    assert_eq!(public.methods["drive"], RUNNER_CAPS);
    assert!(pin_for(&s, &app, None, &Default::default(), "other", "2.0.1").is_none());
    let own = pin_for(&s, &app, None, &Default::default(), "app", "1.0.0").unwrap();
    assert!(!own.refused, "the app's own release");

    let (s, app) = packages("private", true);
    let private = pin_for(&s, &app, None, &Default::default(), "other", "2.0.0").unwrap();
    assert_eq!(
        private,
        refused(other(0)),
        "a private release of another org"
    );
    assert!(pin_for(
        &packages("public", false).0,
        &app,
        None,
        &Default::default(),
        "other",
        "2.0.0"
    )
    .is_none());

    // Alice belongs to `o2` too; the app's release is still private to `o1` alone.
    let (mut s, app) = packages("private", true);
    let _prev = s.orgs.records.insert("o2".into(), member_of_o2());
    let private = pin_for(&s, &app, None, &Default::default(), "other", "2.0.0").unwrap();
    assert_eq!(private, refused(other(0)), "the owner's membership in o2");
}

fn member_of_o2() -> crate::types::Org {
    serde_json::from_value(json!({
        "orgId": "o2", "name": "o2", "members": { "alice": "member" }, "teams": {},
    }))
    .unwrap()
}

fn org_of(id: &str, members: &[&str]) -> crate::types::Org {
    let members: serde_json::Map<String, Value> = (members.iter())
        .map(|m| ((*m).to_owned(), json!("member")))
        .collect();
    serde_json::from_value(json!({ "orgId": id, "name": id, "members": members, "teams": {} }))
        .unwrap()
}

/// `packages("private", true)`: `other@2.0.0` private to `o2`, with `dave` in `o2` and `erin` in
/// `o3`; the app's owner, alice, is in neither.
fn private_to_o2() -> (crate::system::SystemState, AppRecord) {
    let (mut s, app) = packages("private", true);
    let _o2 = s.orgs.records.insert("o2".into(), org_of("o2", &["dave"]));
    let _o3 = s.orgs.records.insert("o3".into(), org_of("o3", &["erin"]));
    (s, app)
}

fn by_org(p: JobPin) -> JobPin {
    JobPin { by_org: true, ..p }
}

#[test]
fn a_start_naming_a_method_with_a_separator_is_never_read_as_another_module() {
    let j = submitted_job();
    let held = [pin(0xaa)];
    for method in [
        "pkg@1.0.0:drive@1:x",
        "pkg@1.0.0:dri/ve",
        "pkg@1.0.0:a:b",
        "pkg/x@1.0.0:drive",
    ] {
        assert_eq!(
            judge_held(&j, &held, &starting(method), &[], &[]),
            Err(BAD_COMMANDS),
            "{method}"
        );
    }
    judge_held(&j, &held, &starting("pkg@1.0.0:drive"), &[], &[]).unwrap();
}

#[test]
fn a_member_of_an_org_the_release_was_installed_for_may_pin_it_and_no_one_else() {
    let (s, app) = private_to_o2();
    let for_dave = pin_for(
        &s,
        &app,
        Some("dave"),
        &Default::default(),
        "other",
        "2.0.0",
    )
    .unwrap();
    assert_eq!(for_dave, by_org(other(0xcc)));
    for who in [Some("erin"), Some("alice"), Some("nobody"), None] {
        let p = pin_for(&s, &app, who, &Default::default(), "other", "2.0.0").unwrap();
        assert_eq!(p, refused(other(0)), "{who:?}");
    }
    let (mut s, app) = private_to_o2();
    s.orgs.records.get_mut("o2").unwrap().members.clear();
    let p = pin_for(
        &s,
        &app,
        Some("dave"),
        &Default::default(),
        "other",
        "2.0.0",
    )
    .unwrap();
    assert_eq!(p, refused(other(0)), "dave left o2");
}

#[test]
fn a_release_allowed_by_another_rule_is_not_marked_as_the_orgs() {
    let (mut s, app) = private_to_o2();
    let _o1 = s.orgs.records.insert("o1".into(), org_of("o1", &["dave"]));
    let own = pin_for(&s, &app, Some("dave"), &Default::default(), "app", "1.0.0").unwrap();
    assert!(!own.refused && !own.by_org, "the app's own release");
    let (mut s, app) = packages("public", true);
    let _o2 = s.orgs.records.insert("o2".into(), org_of("o2", &["dave"]));
    let public = pin_for(
        &s,
        &app,
        Some("dave"),
        &Default::default(),
        "other",
        "2.0.0",
    )
    .unwrap();
    assert!(!public.refused && !public.by_org, "a public release");
}

#[test]
fn a_submitter_who_left_the_org_is_refused_at_the_next_start() {
    let (mut s, app) = private_to_o2();
    let held = [by_org(other(0xcc))];
    let named = [("other".to_owned(), "2.0.0".to_owned())];
    assert_eq!(
        leader_pins(&s, &app, Some("dave"), &Default::default(), &held, &named),
        []
    );

    let mut w = world();
    submit_pinned(&mut w, "other@2.0.0:drive", held.to_vec());
    assert_eq!(w.r.machine.job_pins("j0-1-0"), held);
    end_pinned(&mut w, T0, &json!({ "v": 1, "commands": [] }), Vec::new());
    assert_eq!(job(&w).state, JobState::Running, "dave is still in o2");

    s.orgs.records.get_mut("o2").unwrap().members.clear();
    let revoked = leader_pins(&s, &app, Some("dave"), &Default::default(), &held, &named);
    assert_eq!(revoked, [refused(other(0))]);
    end_pinned(&mut w, "j0-1-0:t1", &starting("other@2.0.0:drive"), revoked);
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(MODULE_NOT_ALLOWED))
    );
    assert_eq!(w.r.machine.job_pins("j0-1-0"), held, "the pin is kept");
}

#[test]
fn a_runner_the_org_alone_allowed_stops_the_job_when_the_submitter_leaves() {
    let (mut s, app) = private_to_o2();
    let held = [by_org(other(0xcc))];
    let runner = "other@2.0.0:drive";
    let idle = json!({ "v": 1, "commands": [] });
    let named = named_packages(idle.to_string().as_bytes(), runner);
    assert_eq!(named, [("other".to_owned(), "2.0.0".to_owned())]);
    let orgs = Default::default();
    assert_eq!(
        leader_pins(&s, &app, Some("dave"), &orgs, &held, &named),
        []
    );

    s.orgs.records.get_mut("o2").unwrap().members.clear();
    let revoked = leader_pins(&s, &app, Some("dave"), &orgs, &held, &named);
    assert_eq!(revoked, [refused(other(0))]);
    let mut w = world();
    submit_pinned(&mut w, runner, held.to_vec());
    end_pinned(&mut w, T0, &idle, revoked);
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(MODULE_NOT_ALLOWED)),
        "the runner's next tick never starts"
    );
}

#[test]
fn a_runner_tick_that_follows_the_last_step_is_judged_before_it_starts() {
    let runner = "other@2.0.0:drive";
    let held = [by_org(other(0xcc))];
    let mut w = world();
    submit_pinned(&mut w, runner, held.to_vec());
    end_pinned(&mut w, T0, &starting(runner), Vec::new());
    let step = "j0-1-0:s0.0";
    let mut ended = tick_final(&mut w, step, b"\"ok\"", Vec::new(), None);
    ended.pins = vec![refused(other(0))];
    let a = w.finish(ended);
    assert!(a.status == Status::Ok, "{a:?}");
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(MODULE_NOT_ALLOWED))
    );
    assert!(w
        .r
        .machine
        .state
        .component
        .tables
        .runs()
        .get("j0-1-0:t1")
        .is_none());
}

#[test]
fn a_leader_judges_the_runner_when_a_step_ends() {
    let (mut s, app) = private_to_o2();
    let held = [by_org(other(0xcc))];
    let named = named_packages(b"", "other@2.0.0:drive");
    s.orgs.records.get_mut("o2").unwrap().members.clear();
    let pins = leader_pins(&s, &app, Some("dave"), &Default::default(), &held, &named);
    assert_eq!(pins, [refused(other(0))]);
}

#[test]
fn an_org_read_from_its_own_shard_overrides_the_roots_copy_of_its_members() {
    let (s, app) = private_to_o2();
    let shard: std::collections::BTreeMap<_, _> =
        [("o2".to_owned(), org_of("o2", &["erin"]))].into();
    let p = pin_for(&s, &app, Some("dave"), &shard, "other", "2.0.0").unwrap();
    assert_eq!(
        p,
        refused(other(0)),
        "root still lists dave, the shard does not"
    );
    let p = pin_for(&s, &app, Some("erin"), &shard, "other", "2.0.0").unwrap();
    assert_eq!(
        p,
        by_org(other(0xcc)),
        "the shard lists erin, root does not"
    );
}

#[test]
fn a_leader_revokes_only_a_pin_the_org_alone_allowed_and_apply_takes_no_other_revocation() {
    let (s, app) = private_to_o2();
    let named = [("other".to_owned(), "2.0.0".to_owned())];
    let plain = [other(0xcc)];
    assert_eq!(
        leader_pins(&s, &app, Some("erin"), &Default::default(), &plain, &named),
        []
    );
    let held = [by_org(other(0xcc))];
    let j = submitted_job();
    let list = starting("other@2.0.0:drive");
    assert_eq!(
        judge_held(&j, &plain, &list, &[], &[refused(other(0))]),
        Ok(judge_held(&j, &plain, &list, &[], &[]).unwrap()),
        "a pin of another rule cannot be revoked by a tick's list"
    );
    assert_eq!(
        judge_held(&j, &held, &list, &[], &[refused(other(0))]),
        Err(MODULE_NOT_ALLOWED)
    );
    let rebuilt = judge_held(&j, &held, &list, &[], &[other(0xdd)]).unwrap();
    assert_eq!(rebuilt.starts[0].resolved.bundle, Some("cc".repeat(32)));
    assert!(
        rebuilt.pins.is_empty(),
        "a held pin is never replaced by another build"
    );
}

#[test]
fn a_private_release_the_submitters_org_lacks_is_refused_however_the_module_is_named() {
    let (s, app) = private_to_o2();
    for who in [Some("erin"), None] {
        let p = pin_for(&s, &app, who, &Default::default(), "other", "2.0.0").unwrap();
        assert!(p.refused, "{who:?}");
        let j = submitted_job();
        let own = starting("other@2.0.0:drive");
        assert_eq!(
            judge_pinned(&j, &own, &[], std::slice::from_ref(&p)),
            Err(MODULE_NOT_ALLOWED),
            "a start naming the release that a pipeline's `self` resolved to"
        );
        let mut w = world();
        submit_pinned(&mut w, "other@2.0.0:drive", vec![p]);
        assert!(w.r.machine.job("j0-1-0").is_none(), "as the runner");
    }
}

#[test]
fn module_refusals_are_decided_by_the_log_not_by_a_replicas_packages() {
    // The leader's store refuses `other@2.0.0`, or lacks it; a follower's allows it.
    for (leader, code) in [
        (packages("private", true), MODULE_NOT_ALLOWED),
        (packages("public", false), MODULE_UNAVAILABLE),
    ] {
        let follower = packages("public", true);
        let theirs = pin_for(
            &follower.0,
            &follower.1,
            None,
            &Default::default(),
            "other",
            "2.0.0",
        );
        assert!(
            theirs.is_some_and(|p| !p.refused),
            "the follower would allow it"
        );
        let pins: Vec<JobPin> = pin_for(
            &leader.0,
            &leader.1,
            None,
            &Default::default(),
            "other",
            "2.0.0",
        )
        .into_iter()
        .collect();
        let outcomes: Vec<(Job, Vec<JobPin>)> = (0..2)
            .map(|_| {
                let mut w = submitted(None);
                end_pinned(&mut w, T0, &starting("other@2.0.0:drive"), pins.clone());
                (job(&w), w.r.machine.job_pins("j0-1-0"))
            })
            .collect();
        assert_eq!(outcomes[0], outcomes[1]);
        let (j, held) = &outcomes[0];
        assert_eq!(
            (j.state, j.reason.as_deref()),
            (JobState::Failed, Some(code))
        );
        assert!(j.open_steps == 0 && held.is_empty(), "{j:?}");
    }
}

#[test]
fn the_owners_org_membership_never_widens_what_an_app_may_pin() {
    let o2 = member_of_o2();
    for app_vis in ["public", "private-no-org"] {
        let (mut s, app) = packages("private", true);
        let _prev = s.orgs.records.insert("o2".into(), o2.clone());
        let v = s
            .packages
            .records
            .get_mut("app")
            .unwrap()
            .versions
            .get_mut("1.0.0")
            .unwrap();
        if app_vis == "public" {
            v.visibility = Some(crate::system::Visibility::Public);
        }
        v.orgs.clear();
        let pin = pin_for(&s, &app, None, &Default::default(), "other", "2.0.0").unwrap();
        assert!(
            pin.refused,
            "{app_vis} app pinned org o2's private release: {pin:?}"
        );
    }
}

/// A pin of package `p<n>` with every method a release may record.
fn wide_pin(n: usize) -> JobPin {
    JobPin {
        package: format!("p{n}"),
        version: "1.0.0".into(),
        refused: false,
        by_org: false,
        compute: format!("{:02x}", n + 1).repeat(32),
        methods: (0..calimero_app_host::MAX_JOB_METHODS)
            .map(|m| (format!("method-{m:03}"), RUNNER_CAPS))
            .collect(),
    }
}

fn row_bytes(w: &World) -> usize {
    serde_json::to_vec(&job(w)).unwrap().len()
}

#[test]
fn a_job_row_stays_small_whatever_it_pins_starts_and_delivers() {
    const ROW: usize = 8 * 1024;
    let roomy = Units {
        fuel: 1_000_000,
        wall_ms: 100_000_000,
    };
    let mut w = submitted(Some(roomy));
    let mut pins: Vec<JobPin> = (0..calimero_app_host::MAX_JOB_MODULES)
        .map(wide_pin)
        .collect();
    let starts: Vec<Value> = (pins.iter().enumerate())
        .map(|(n, p)| {
            let method = format!("{}@{}:method-000", p.package, p.version);
            json!({ "start": { "step": format!("s{n}"), "method": method } })
        })
        .collect();
    end_pinned(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": starts }),
        pins.clone(),
    );
    pins.sort_by(|a, b| a.package.cmp(&b.package));
    assert_eq!(w.r.machine.job_pins("j0-1-0"), pins);
    assert!(
        row_bytes(&w) < ROW,
        "{} bytes with 16 wide pins",
        row_bytes(&w)
    );

    let mut w = submitted(Some(roomy));
    let f = file_mark(4);
    let deliver = json!({ "deliver": { "file": f.id, "name": "out.bin" } });
    for tick in 0..MAX_JOB_DELIVERIES / MAX_TICK_DELIVERS {
        let list = json!({ "v": 1, "commands": vec![deliver.clone(); MAX_TICK_DELIVERS] });
        end_tick(&mut w, &format!("j0-1-0:t{tick}"), &list, vec![f.clone()]);
    }
    assert_eq!(job(&w).state, JobState::Running);
    assert_eq!(
        w.r.machine.job_deliveries("j0-1-0").len(),
        MAX_JOB_DELIVERIES
    );
    assert!(
        row_bytes(&w) < ROW,
        "{} bytes with every delivery",
        row_bytes(&w)
    );

    let mut w = submitted(Some(roomy));
    let args = json!({ "k": "a".repeat(100) });
    let starts: Vec<Value> = (0..MAX_TICK_STARTS)
        .map(|n| json!({ "start": { "step": format!("s{n}"), "method": "step", "args": args } }))
        .collect();
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": starts }),
        Vec::new(),
    );
    assert_eq!(w.r.machine.job_steps("j0-1-0", 0).len(), MAX_TICK_STARTS);
    assert!(
        row_bytes(&w) < ROW,
        "{} bytes with every start",
        row_bytes(&w)
    );
}

/// A well-formed output mark of one segment made from `n`, for counts past `u8`.
fn mark(n: u16) -> FileMark {
    let mut seg = [7u8; 32];
    seg[..2].copy_from_slice(&n.to_le_bytes());
    FileMark {
        id: hex::encode(crate::files::file_id(&[seg])),
        sha256: calimero_log::Bytes(vec![9; 32]),
        segments: vec![hex::encode(seg)],
        ..FileMark::fixture(1, 10)
    }
}

/// A world whose job `j1` has a roomy budget and whose tick 0 started `n` steps of `step`.
fn with_steps(n: usize) -> World {
    let mut w = submitted(Some(Units {
        fuel: 100_000,
        wall_ms: 100_000_000,
    }));
    let starts: Vec<Value> = (0..n)
        .map(|i| json!({ "start": { "step": format!("s{i}"), "method": "step" } }))
        .collect();
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": starts }),
        Vec::new(),
    );
    w
}

fn args_of(w: &World, run: &str) -> Value {
    serde_json::from_slice(&w.record(run).args.0).unwrap()
}

fn ids(marks: &[FileMark]) -> Vec<String> {
    marks.iter().map(|m| m.id.clone()).collect()
}

#[test]
fn the_next_tick_starts_when_the_last_step_ends_whatever_order_they_end_in() {
    let mut w = with_steps(2);
    let (a, b) = (file_mark(5), file_mark(6));
    let _done = end_done(&mut w, "j0-1-0:s0.1", b"\"ok\"", vec![b.clone()]);
    assert!(
        w.r.machine.run_record("j0-1-0:t1").is_none(),
        "step 0 still runs"
    );
    assert_eq!(job(&w).open_steps, 1);
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", vec![a.clone()]);
    let step = |o: &FileMark| json!({ "status": "done", "reason": null, "outputs": [o.id] });
    assert_eq!(
        args_of(&w, "j0-1-0:t1"),
        json!({ "tick": 1, "state": false, "steps": [step(&a), step(&b)] })
    );
    let inputs: Vec<String> = w
        .record("j0-1-0:t1")
        .inputs
        .iter()
        .map(|i| i.id.clone())
        .collect();
    let j = job(&w);
    assert_eq!(inputs, std::slice::from_ref(&j.yaml.id), "the yaml only");
    assert_eq!((j.open_steps, j.ticks, j.runs), (0, 2, 4));
    assert!(
        w.r.machine.job_steps("j0-1-0", 0).len() == 2,
        "tick 0's rows stay for tick 1's selectors"
    );
    assert_eq!(j.budget.held, Units::of(RUNNER_CAPS), "only tick 1's grant");
}

#[test]
fn a_step_that_fails_is_lost_times_out_or_is_refused_reaches_the_next_tick_as_a_fixed_code() {
    // Room for every retry a lost step takes past the next tick's reserve.
    let mut w = wide_tick(5);
    let mut fuel = list_failing(&mut w, "j0-1-0:s0.0", "");
    let digest = parse_hex32(&w.record("j0-1-0:s0.0").attempts[0].assignment_digest).unwrap();
    if let Some(rep) = fuel.report.as_mut() {
        rep.reason = Some(FailReason::Fuel);
        fuel.signature = Some(sign_report(&job_key(1), &digest, rep).unwrap());
    }
    fuel.outcome = FinalOutcome::Failed {
        reason: FailedReason::Fuel,
    };
    let a = w.finish(fuel);
    assert!(a.status == Status::Ok, "{a:?}");
    for (run, outcome) in [
        (
            "j0-1-0:s0.1",
            FinalOutcome::Failed {
                reason: FailedReason::Lost,
            },
        ),
        (
            "j0-1-0:s0.2",
            FinalOutcome::Failed {
                reason: FailedReason::Timeout,
            },
        ),
        (
            "j0-1-0:s0.3",
            FinalOutcome::Failed {
                reason: FailedReason::Refused,
            },
        ),
    ] {
        let lost = outcome
            == FinalOutcome::Failed {
                reason: FailedReason::Lost,
            };
        let refused = outcome
            == FinalOutcome::Failed {
                reason: FailedReason::Refused,
            };
        let tries = match (lost, refused) {
            (true, _) => crate::component::runs::MAX_ATTEMPTS,
            (_, true) => 0,
            _ => 1,
        };
        for k in 1..=tries {
            let _a = w.assign(run, &job_key(u8::try_from(k).unwrap()));
        }
        let a = w.finish(leader(&w, run, outcome));
        assert!(a.status == Status::Ok, "{run}: {a:?}");
    }
    let _done = end_done(&mut w, "j0-1-0:s0.4", b"\"STEP-RESULT\"", Vec::new());
    let end =
        |status: &str, reason: Value| json!({ "status": status, "reason": reason, "outputs": [] });
    assert_eq!(
        args_of(&w, "j0-1-0:t1")["steps"],
        json!([
            end("failed", json!("fuel")),
            end("failed", json!("lost")),
            end("failed", json!("timeout")),
            end("failed", json!("refused")),
            end("done", Value::Null),
        ])
    );
    let args = String::from_utf8(w.record("j0-1-0:t1").args.0.clone()).unwrap();
    assert!(!args.contains("STEP-"), "{args}");
}

#[test]
fn a_ticks_inputs_are_its_document_and_state_only_and_its_args_name_every_output() {
    let mut w = with_steps(2);
    let first: Vec<FileMark> = (0..40).map(mark).collect();
    let second: Vec<FileMark> = (40..80).map(mark).collect();
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", first.clone());
    let _done = end_done(&mut w, "j0-1-0:s0.1", b"\"ok\"", second.clone());
    let steps = args_of(&w, "j0-1-0:t1")["steps"].clone();
    assert_eq!(steps[0]["outputs"], json!(ids(&first)));
    assert_eq!(steps[1]["outputs"], json!(ids(&second)));
    let j = job(&w);
    let expected: Vec<_> = std::iter::once(j.yaml).chain(j.state_file).collect();
    assert_eq!(w.record("j0-1-0:t1").inputs, expected, "no step output");
}

#[test]
fn a_ticks_steps_forward_at_most_its_limit_of_outputs_counted_in_start_order() {
    let mut w = with_steps(3);
    let big = |from: u16| (from..from + 300).map(mark).collect::<Vec<_>>();
    // Ends out of order: the count still follows start order.
    let _done = end_done(&mut w, "j0-1-0:s0.2", b"\"ok\"", vec![mark(9_000)]);
    let _done = end_done(&mut w, "j0-1-0:s0.1", b"\"ok\"", big(1_000));
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", big(0));
    let steps = args_of(&w, "j0-1-0:t1")["steps"].clone();
    assert_eq!(steps[0]["outputs"].as_array().unwrap().len(), 300);
    assert_eq!(
        steps[1],
        json!({ "status": "failed", "reason": STEP_TOO_MANY_OUTPUTS, "outputs": [] })
    );
    assert_eq!(steps[2]["outputs"], json!([mark(9_000).id]));
    const { assert!(300 < MAX_TICK_STEP_OUTPUTS && 600 > MAX_TICK_STEP_OUTPUTS) };
}

/// Job `j1` at tick 1, after its tick 0's steps made `outputs` each (a run writes at most 1,000
/// files); `list` is what tick 1 returns.
fn collect_after(outputs: &[Vec<FileMark>], list: &Value) -> World {
    let mut w = wide_tick(outputs.len());
    for (i, made) in outputs.iter().enumerate() {
        let _done = end_done(&mut w, &format!("j0-1-0:s0.{i}"), b"\"ok\"", made.clone());
    }
    end_tick(&mut w, "j0-1-0:t1", list, Vec::new());
    w
}

/// `steps` steps of `per` distinct outputs each.
fn made(steps: usize, per: usize) -> Vec<Vec<FileMark>> {
    let n = |i: usize, j: usize| u16::try_from(i * per + j).unwrap();
    (0..steps)
        .map(|i| (0..per).map(|j| mark(n(i, j))).collect())
        .collect()
}

fn collecting(selector: &Value) -> Value {
    json!({ "v": 1, "commands": [
        { "start": { "step": "c", "method": "step", "inputs": [selector] } }] })
}

#[test]
fn a_collect_names_its_inputs_by_selector_past_the_run_and_list_limits() {
    let per_run = calimero_app_host::MAX_NEW_FILES;
    let outputs = made(MAX_START_INPUTS / per_run, per_run);
    let all: Vec<&FileMark> = outputs.iter().flatten().collect();
    assert_eq!(all.len(), MAX_START_INPUTS);
    let cases = [
        (json!({ "outputsOf": { "tick": 0 } }), all.clone()),
        (
            json!({ "outputsOf": { "step": "s3" } }),
            outputs[3].iter().collect(),
        ),
    ];
    for (selector, want) in cases {
        let w = collect_after(&outputs, &collecting(&selector));
        let want: Vec<String> = want.iter().map(|o| job_file_id("j0-1-0", &o.id)).collect();
        let got = w.record("j0-1-0:s1.0").inputs;
        let got: Vec<String> = got.iter().map(|i| i.id.clone()).collect();
        assert_eq!(got, want, "{selector}");
        assert!(want.len() >= per_run && per_run > calimero_app_host::MAX_RUN_INPUTS);
        assert_eq!(job(&w).state, JobState::Running, "{selector}");
    }
}

#[test]
fn a_selector_names_only_this_jobs_steps() {
    let refused = [
        json!({ "outputsOf": { "step": "theirs" } }),
        json!({ "outputsOf": { "step": "s".repeat(60_000) } }),
        json!({ "outputsOf": { "step": "s0", "job": "j9-9-9" } }),
        json!({ "outputsOf": { "tick": 5 } }),
    ];
    for selector in refused {
        let mut w = with_steps(1);
        let theirs = StepRow {
            job: "j9-9-9".into(),
            step: "theirs".into(),
            method: String::new(),
            run: "j9-9-9:s0.0".into(),
            end: Some(StepEnd {
                status: StepStatus::Done,
                reason: None,
                outputs: vec![file_mark(3).id],
            }),
            fail_fast: None,
        };
        let mut rows = w.r.machine.state.component.tables.job_steps();
        let _new = rows.insert(("j9-9-9".into(), 0, 0), theirs);
        let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", vec![file_mark(3)]);
        end_tick(&mut w, "j0-1-0:t1", &collecting(&selector), Vec::new());
        let j = job(&w);
        assert_eq!(
            (j.state, j.reason.as_deref()),
            (JobState::Failed, Some(BAD_COMMANDS)),
            "{selector}"
        );
        assert!(
            w.r.machine.run_record("j0-1-0:s1.0").is_none(),
            "{selector}"
        );
    }
}

#[test]
fn a_selector_past_the_input_bound_fails_the_job_with_its_own_code() {
    let per_run = calimero_app_host::MAX_NEW_FILES;
    let mut outputs = made(MAX_START_INPUTS / per_run, per_run);
    outputs.push(vec![mark(u16::try_from(MAX_START_INPUTS).unwrap())]);
    let selector = json!({ "outputsOf": { "tick": 0 } });
    let w = collect_after(&outputs, &collecting(&selector));
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(TOO_MANY_START_INPUTS))
    );
    assert!(w.r.machine.run_record("j0-1-0:s1.0").is_none());
}

/// `per_run` outputs from each of `steps` steps, then a tick whose `starts` start steps each name `inputs`.
fn collecting_starts(starts: usize, inputs: &[Value]) -> World {
    let per_run = calimero_app_host::MAX_NEW_FILES;
    let outputs = made(MAX_START_INPUTS / per_run, per_run);
    let commands: Vec<Value> = (0..starts)
        .map(
            |i| json!({ "start": { "step": format!("c{i}"), "method": "step", "inputs": inputs } }),
        )
        .collect();
    collect_after(&outputs, &json!({ "v": 1, "commands": commands }))
}

fn tick_selector() -> Value {
    json!({ "outputsOf": { "tick": 0 } })
}

#[test]
fn a_ticks_selectors_are_charged_for_every_id_they_expand_overlaps_included() {
    let steps = MAX_START_INPUTS / calimero_app_host::MAX_NEW_FILES;
    let mut inputs = vec![tick_selector()];
    inputs.extend((0..steps).map(|i| json!({ "outputsOf": { "step": format!("s{i}") } })));
    let starts = MAX_TICK_START_INPUTS / MAX_START_INPUTS;
    let w = collecting_starts(starts, &inputs);
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(TOO_MANY_START_INPUTS)),
        "each start expands twice the files it names: {starts} starts pass the tick's bound"
    );
}

#[test]
fn a_selector_a_start_repeats_is_expanded_and_charged_once() {
    let repeated = vec![tick_selector(); 3];
    let starts = (MAX_TICK_START_INPUTS / MAX_START_INPUTS) - 1;
    let w = collecting_starts(starts, &repeated);
    assert_eq!(job(&w).state, JobState::Running);
    for i in 0..starts {
        let run = w.record(&format!("j0-1-0:s1.{i}"));
        assert_eq!(run.inputs.len(), MAX_START_INPUTS, "start {i}");
    }
}

#[test]
fn a_written_id_a_selector_also_names_is_taken_once_in_either_order() {
    let collect = |inputs: &[Value]| {
        let starts = json!([{ "start": { "step": "c0", "method": "step", "inputs": inputs } }]);
        collect_after(&made(2, 3), &json!({ "v": 1, "commands": starts }))
    };
    let named = json!(mark(1).id);
    for inputs in [
        vec![tick_selector(), named.clone()],
        vec![named.clone(), tick_selector()],
    ] {
        let w = collect(&inputs);
        assert_eq!(job(&w).state, JobState::Running, "{inputs:?}");
        assert_eq!(inputs_of(&w, "j0-1-0:s1.0").len(), 6, "{inputs:?}");
    }
    let twice = collect(&[named.clone(), named]);
    assert_eq!(job(&twice).reason.as_deref(), Some(BAD_COMMANDS));
}

/// `waves` ticks of `per` steps named `s0`.. each making one file, all ended, the next tick's runner running.
fn waves(waves: usize, per: usize) -> World {
    let start = |_: usize| -> Value {
        let starts: Vec<Value> = (0..per)
            .map(|i| json!({ "start": { "step": format!("s{i}"), "method": "step" } }))
            .collect();
        json!({ "v": 1, "commands": starts })
    };
    let mut w = wide_tick(per);
    for tick in 0..waves {
        for i in 0..per {
            let made = vec![mark(u16::try_from(tick * per + i).unwrap())];
            let _done = end_done(&mut w, &format!("j0-1-0:s{tick}.{i}"), b"\"ok\"", made);
        }
        if tick + 1 < waves {
            end_tick(
                &mut w,
                &format!("j0-1-0:t{}", tick + 1),
                &start(tick),
                Vec::new(),
            );
        }
    }
    w
}

fn inputs_of(w: &World, run: &str) -> Vec<String> {
    w.record(run).inputs.iter().map(|i| i.id.clone()).collect()
}

#[test]
fn a_selector_reaches_every_earlier_tick_not_only_the_one_before() {
    let (per, count) = (64, 3);
    let mut w = waves(count, per);
    let (done, name) = (json!({ "outputsOf": { "step": "s5" } }), "j0-1-0:t3");
    let ticks: Vec<Value> = (0..count)
        .map(|n| json!({ "outputsOf": { "tick": n } }))
        .collect();
    let list = json!({ "v": 1, "commands": [
        { "start": { "step": "one", "method": "step", "inputs": [done] } },
        { "start": { "step": "all", "method": "step", "inputs": ticks } },
    ] });
    end_tick(&mut w, name, &list, Vec::new());
    assert_eq!(job(&w).state, JobState::Running);
    let want = |ns: Vec<usize>| -> Vec<String> {
        ns.into_iter()
            .map(|n| job_file_id("j0-1-0", &mark(u16::try_from(n).unwrap()).id))
            .collect()
    };
    let one = want((0..count).map(|t| t * per + 5).collect());
    assert_eq!(inputs_of(&w, "j0-1-0:s3.0"), one, "s5 of each wave");
    let all = want((0..count * per).collect());
    assert!(all.len() > calimero_app_host::MAX_RUN_INPUTS);
    assert_eq!(inputs_of(&w, "j0-1-0:s3.1"), all, "every wave, in order");
}

#[test]
fn a_step_selector_reads_the_rows_of_that_step_alone() {
    let reads = |per: usize| {
        let w = waves(3, per);
        let tables = &w.r.machine.state.component.tables;
        let before = tables.store().reads();
        let steps = StepRows {
            tables,
            job: "j0-1-0",
        };
        let got = steps.of_step("s0", 3, &mut 100_000).expect("no such step");
        assert_eq!(got.len(), 3, "s0 of each wave");
        tables.store().reads() - before
    };
    assert_eq!(reads(40), reads(2));
}

/// Plants `n` ended `name` steps in `tick` of job `j0-1-0`, each making `per` files.
fn plant_rows(w: &mut World, tick: u32, name: &str, n: u32, per: usize) {
    let mut rows = w.r.machine.state.component.tables.job_steps();
    for i in 0..n {
        let row = StepRow {
            job: "j0-1-0".into(),
            step: name.into(),
            method: String::new(),
            run: format!("j0-1-0:s{tick}.{i}"),
            end: Some(StepEnd {
                status: StepStatus::Done,
                reason: None,
                outputs: (0..per).map(|k| format!("{i:08x}{k:056x}")).collect(),
            }),
            fail_fast: None,
        };
        let _new = rows.insert(("j0-1-0".into(), tick, i), row);
    }
}

#[test]
fn a_selector_stops_reading_rows_once_the_ticks_bound_is_spent() {
    let cap = 100;
    for (case, of_tick) in [("by step", false), ("by tick", true)] {
        let mut w = waves(1, 1);
        plant_rows(&mut w, 0, "x", 5_000, 0);
        let tables = &w.r.machine.state.component.tables;
        let before = tables.store().reads();
        let steps = StepRows {
            tables,
            job: "j0-1-0",
        };
        let mut left = cap;
        let got = if of_tick {
            steps.of_tick(0, 1, &mut left)
        } else {
            steps.of_step("x", 1, &mut left)
        };
        assert_eq!(got, Err(TOO_MANY_START_INPUTS), "{case}");
        let read = tables.store().reads() - before;
        assert!(read <= 4 * (cap as u64 + 1), "{case}: {read} reads");
    }
}

#[test]
fn rows_that_made_nothing_still_count_against_a_ticks_bound() {
    let mut w = wide_tick(MAX_TICK_STARTS);
    for i in 0..MAX_TICK_STARTS {
        let _done = end_done(&mut w, &format!("j0-1-0:s0.{i}"), b"\"ok\"", Vec::new());
    }
    let selector = json!({ "outputsOf": { "tick": 0 } });
    let starts: Vec<Value> = (0..MAX_TICK_STARTS)
        .map(|i| json!({ "start": { "step": format!("c{i}"), "method": "step", "inputs": [selector] } }))
        .collect();
    end_tick(
        &mut w,
        "j0-1-0:t1",
        &json!({ "v": 1, "commands": starts }),
        Vec::new(),
    );
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(TOO_MANY_START_INPUTS)),
        "{MAX_TICK_STARTS} starts read {MAX_TICK_STARTS} rows each"
    );
}

#[test]
fn a_tick_that_started_nothing_is_as_unknown_as_a_step_no_one_named() {
    for selector in [
        json!({ "outputsOf": { "tick": 1 } }),
        json!({ "outputsOf": { "step": "nobody" } }),
    ] {
        let mut w = waves(3, 1);
        let mut rows = w.r.machine.state.component.tables.job_steps();
        let _gone = rows.remove(&("j0-1-0".into(), 1, 0));
        end_tick(&mut w, "j0-1-0:t3", &collecting(&selector), Vec::new());
        assert_eq!(job(&w).reason.as_deref(), Some(BAD_COMMANDS), "{selector}");
    }
}

#[test]
fn a_job_keeps_the_ids_of_its_steps_up_to_a_bound_and_later_steps_end_too_many_outputs() {
    let (mut j, cap) = (submitted_job(), 50);
    let done = || StepEnd {
        status: StepStatus::Done,
        reason: None,
        outputs: vec!["a".repeat(64)],
    };
    let ends: Vec<StepEnd> = (0..cap + 5)
        .map(|_| keep_within_bound(&mut j, done(), cap))
        .collect();
    let kept: usize = ends.iter().map(|e| e.outputs.len()).sum();
    assert_eq!((kept, j.kept_outputs as usize), (cap, cap));
    assert!(ends[..cap].iter().all(|e| e.status == StepStatus::Done));
    for over in &ends[cap..] {
        assert_eq!(
            (over.status, over.reason.as_deref(), over.outputs.len()),
            (StepStatus::Failed, Some(STEP_TOO_MANY_OUTPUTS), 0)
        );
    }
}

#[test]
fn a_step_that_ends_past_the_jobs_production_bound_ends_too_many_outputs() {
    let mut w = wide_tick(1);
    edit_job(&mut w, |j| {
        j.kept_outputs = u32::try_from(MAX_JOB_KEPT_OUTPUTS).unwrap();
    });
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", vec![mark(1)]);
    let row = w.r.machine.job_steps("j0-1-0", 0).remove(0);
    let end = row.end.unwrap();
    assert_eq!(end.reason.as_deref(), Some(STEP_TOO_MANY_OUTPUTS));
    assert!(end.outputs.is_empty());
}

#[test]
fn a_released_jobs_step_rows_go_a_bounded_page_per_sweep_and_its_row_slims_after_the_last() {
    let mut w = submitted(None);
    let rows = u32::try_from(JOB_RELEASE_STEP).unwrap() * 3 + 5;
    plant_rows(&mut w, 0, "x", rows, 0);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let left = |w: &World| w.r.machine.job_steps("j0-1-0", 0).len();
    let mut at = w.r.machine.state.component.head.last_ts_ms;
    let mut seen = vec![left(&w)];
    for _ in 0..6 {
        at += SWEEP_EVERY_MS;
        sweep_at(&mut w, at);
        seen.push(left(&w));
        let slim = job(&w).inputs.is_empty();
        assert_eq!(
            slim,
            *seen.last().unwrap() == 0,
            "slim only once none are left"
        );
    }
    assert!(
        seen.windows(2).all(|p| p[0] - p[1] <= JOB_RELEASE_STEP),
        "{seen:?}"
    );
    assert_eq!(*seen.last().unwrap(), 0, "{seen:?}");
    let queue = w.r.machine.state.component.tables.job_releasing();
    assert!(queue.get(&"j0-1-0".to_owned()).is_none());
}

#[test]
fn a_selector_naming_the_current_or_a_future_tick_fails_the_job() {
    for n in [3, 4, 99] {
        let mut w = waves(3, 2);
        let selector = json!({ "outputsOf": { "tick": n } });
        end_tick(&mut w, "j0-1-0:t3", &collecting(&selector), Vec::new());
        let j = job(&w);
        assert_eq!(
            (j.state, j.reason.as_deref()),
            (JobState::Failed, Some(BAD_COMMANDS)),
            "tick {n}"
        );
    }
}

#[test]
fn replicas_applying_the_same_ticks_and_steps_hold_identical_tables() {
    let run = || {
        let mut w = world();
        submit_pinned(&mut w, PKG, vec![pin(0xaa)]);
        let f = file_mark(4);
        let list = json!({ "v": 1, "commands": [
            { "start": { "step": "a", "method": "other@2.0.0:drive", "inputs": [f.id] } },
            { "start": { "step": "b", "method": "step" } },
            { "deliver": { "file": f.id, "name": "out.csv" } },
        ] });
        let entry = FinalEntry {
            pins: vec![other(0xcc)],
            ..tick_final(&mut w, T0, list.to_string().as_bytes(), vec![f], None)
        };
        let a = w.finish(entry);
        assert!(a.status == Status::Ok, "{a:?}");
        let _done = end_done(&mut w, "j0-1-0:s0.1", b"\"ok\"", vec![file_mark(5)]);
        let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", vec![file_mark(6)]);
        w
    };
    let (one, two) = (run(), run());
    assert_eq!(exported(&one, true), exported(&two, true));
    let m = &one.r.machine;
    assert_eq!(m.job_pins("j0-1-0"), [other(0xcc), pin(0xaa)]);
    assert_eq!(m.job_deliveries("j0-1-0").len(), 1);
    assert_eq!(
        one.record("j0-1-0:s0.0").compute_bundle,
        Some("cc".repeat(32))
    );
    assert!(m.run_record("j0-1-0:t1").is_some());
}

/// Job `j1` after a tick that started `n` steps, every one granted.
fn wide_tick(n: usize) -> World {
    let big = Units {
        fuel: 1_000_000_000,
        wall_ms: 1_000_000_000_000,
    };
    let mut w = submitted(Some(big));
    edit_job(&mut w, |j| j.budget.max = big);
    let starts: Vec<Value> = (0..n)
        .map(|i| json!({ "start": { "step": format!("s{i}"), "method": "step" } }))
        .collect();
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": starts }),
        Vec::new(),
    );
    assert_eq!(job(&w).open_steps as usize, n, "every step started");
    w
}

#[test]
fn a_jobs_steps_never_evict_the_apps_own_finished_runs() {
    let mut w = wide_tick(MAX_TICK_STARTS);
    w.start("mine");
    let _done = end_done(&mut w, "mine", b"\"ok\"", Vec::new());
    for i in 0..MAX_TICK_STARTS {
        let _done = end_done(&mut w, &format!("j0-1-0:s0.{i}"), b"\"ok\"", Vec::new());
    }
    let (page, _) = w.r.machine.runs_page(100, None);
    assert!(
        w.r.machine.run_record("mine").is_some() && page.iter().any(|r| r.run == "mine"),
        "the app's finished run was evicted by the job's steps"
    );
}

#[test]
fn an_export_names_no_step_run() {
    let w = with_steps(3);
    let export = exported(&w, false);
    assert!(
        !holds(&export, "j0-1-0:s0."),
        "the export names the job's step runs, and so how many a tick started"
    );
}

#[test]
fn replicas_hold_the_same_head_and_tables_after_a_full_tick_and_the_apps_own_runs() {
    let run = || {
        let mut w = wide_tick(MAX_TICK_STARTS);
        w.start("mine");
        let _done = end_done(&mut w, "mine", b"\"ok\"", Vec::new());
        for i in 0..MAX_TICK_STARTS {
            let _done = end_done(&mut w, &format!("j0-1-0:s0.{i}"), b"\"ok\"", Vec::new());
        }
        w
    };
    let (one, two) = (run(), run());
    let head = |w: &World| w.r.engine.group_state(5).get(rows::HEAD).unwrap();
    assert_eq!(head(&one), head(&two));
    assert_eq!(exported(&one, true), exported(&two, true));
    assert!(one.r.machine.run_record("j0-1-0:t1").is_some());
}

#[test]
fn a_jobs_steps_never_advance_the_ids_app_code_draws() {
    let mut w = steps_granted(10_000, &["a", "b", "c"]);
    let before = w.r.machine.state.component.head.last_id;
    for (i, step) in ["j0-1-0:s0.0", "j0-1-0:s0.1", "j0-1-0:s0.2"]
        .iter()
        .enumerate()
    {
        let mut entry = tick_final(&mut w, step, b"", Vec::new(), None);
        entry.id_seq = 100 + i as u64;
        let a = w.finish(entry);
        assert!(a.status == Status::Ok, "{a:?}");
    }
    assert_eq!(
        w.r.machine.state.component.head.last_id, before,
        "app code's next unique_id seq counts the job's step finals"
    );
}

#[test]
fn a_long_job_keeps_the_runs_of_its_last_ended_tick_only() {
    let mut w = submitted(None);
    edit_job(&mut w, |j| j.budget.max.fuel = u64::MAX / 2);
    let ticks = 40;
    let list = json!({ "v": 1, "commands": [] });
    for n in 0..ticks {
        end_tick(&mut w, &format!("j0-1-0:t{n}"), &list, Vec::new());
    }
    assert_eq!(job(&w).state, JobState::Running);
    let kept = |n: usize| w.r.machine.run_record(&format!("j0-1-0:t{n}")).is_some();
    assert!(!kept(ticks - 2), "a run two ticks back is gone");
    assert!(
        kept(ticks - 1),
        "the last ended tick stays while its charge settles"
    );
    assert!(kept(ticks), "the running tick stays");
    let rows = w.r.machine.state.component.tables.job_runs().under(&[]);
    assert_eq!(rows.len(), 2);
}

#[test]
fn another_jobs_endings_never_evict_a_jobs_ended_runs() {
    let mut w = submitted(None);
    edit_job(&mut w, |j| j.budget.max.fuel = u64::MAX / 2);
    let start = json!({ "v": 1, "commands": [{ "start": { "step": "a", "method": "step" } }] });
    end_tick(&mut w, T0, &start, Vec::new());
    end_done(&mut w, "j0-1-0:s0.0", b"", Vec::new());
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-2-0", submission())],
    );
    let mut j2 = w.r.machine.job("j0-2-0").unwrap();
    j2.budget.max.fuel = u64::MAX / 4;
    let _old = (w.r.machine.state.component.tables.jobs()).insert("j0-2-0".into(), j2);
    let list = json!({ "v": 1, "commands": [] });
    for n in 0..2 * MAX_TICK_STARTS + 10 {
        end_tick(&mut w, &format!("j0-2-0:t{n}"), &list, Vec::new());
    }
    for run in ["j0-1-0:t0", "j0-1-0:s0.0"] {
        assert!(
            w.r.machine.run_record(run).is_some(),
            "{run} went before its charge settled"
        );
    }
}

#[test]
fn an_export_names_no_job_run_whatever_its_tick_fans_out() {
    let mut w = submitted(None);
    edit_job(&mut w, |j| {
        j.budget.max = Units {
            fuel: u64::MAX / 2,
            wall_ms: u64::MAX / 2,
        }
    });
    let starts: Vec<Value> = (0..MAX_TICK_STARTS)
        .map(|i| json!({ "start": { "step": format!("n{i}"), "method": "step" } }))
        .collect();
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": starts }),
        Vec::new(),
    );
    for i in 0..MAX_TICK_STARTS {
        end_done(&mut w, &format!("j0-1-0:s0.{i}"), b"", Vec::new());
    }
    assert!(
        holds(&exported(&w, true), "j0-1-0:s0.255"),
        "the state keeps the runs"
    );
    let export = exported(&w, false);
    for id in ["j0-1-0:s", "j0-1-0:t"] {
        assert!(!holds(&export, id), "the export names a job run: {id}");
    }
}

fn cancel(w: &mut World, caller: Caller) {
    let change = JobChange::Cancel {
        job: "j0-1-0".into(),
    };
    call_with(w, caller, None, vec![change]);
}

#[test]
fn the_submitters_cancel_ends_the_job_and_tells_each_of_its_active_runs_to_stop() {
    let mut w = steps_granted(355, &["a", "b"]);
    let runs = ["j0-1-0:s0.0", "j0-1-0:s0.1"];
    cancel(&mut w, person());
    let j = job(&w);
    assert_eq!(j.state, JobState::Cancelled);
    assert!(!(w.r.machine.state.component.head.open_jobs).contains("j0-1-0"));
    for run in runs {
        assert!(w.record(run).cancel_requested, "{run} goes on running");
    }
}

#[test]
fn a_cancel_by_anyone_but_the_submitter_or_of_an_ended_job_changes_nothing() {
    let mut w = steps_granted(355, &["a"]);
    let other = Caller::Account {
        account: "bob".into(),
    };
    cancel(&mut w, other);
    cancel(&mut w, Caller::System);
    assert_eq!(job(&w).state, JobState::Running);
    assert!(!w.record("j0-1-0:s0.0").cancel_requested);
    let key = Caller::ApiKey {
        key: "k".into(),
        account: "ada".into(),
    };
    cancel(&mut w, key);
    assert_eq!(
        job(&w).state,
        JobState::Cancelled,
        "the submitter's own key"
    );
    edit_job(&mut w, |j| j.state = JobState::Failed);
    cancel(&mut w, person());
    assert_eq!(
        job(&w).state,
        JobState::Failed,
        "an ended job stays as it ended"
    );
}

#[test]
fn a_cancelled_jobs_pending_deliveries_still_go_out() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [
        { "deliver": { "file": file_mark(4).id, "name": "out.csv" } },
        { "start": { "step": "a", "method": "step" } },
    ] });
    end_tick(&mut w, T0, &list, vec![file_mark(4)]);
    cancel(&mut w, person());
    assert_eq!(job(&w).state, JobState::Cancelled);
    assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1);
}

fn sweep_at(w: &mut World, ts_ms: u64) {
    let cmd = json!({ "op": "componentSweep", "args": { "ts_ms": ts_ms } });
    w.last += 1;
    let a = w.r.apply(w.last, &raw_entry(&cmd));
    assert!(a.status == Status::Ok, "{a:?}");
}

#[test]
fn a_job_past_its_life_ends_expired_at_the_sweep_and_its_runs_are_told_to_stop() {
    let mut w = steps_granted(355, &["a"]);
    let expires = job(&w).expires_ms;
    assert_eq!(expires, job(&w).created_ts_ms + MAX_JOB_LIFE_MS);
    assert!(!w.r.machine.job_expiry_due(expires - 1));
    assert!(
        w.r.machine.job_expiry_due(expires),
        "an expired job makes a sweep due"
    );
    sweep_at(&mut w, expires - 1);
    assert_eq!(job(&w).state, JobState::Running);
    assert!(!w.record("j0-1-0:s0.0").cancel_requested);
    sweep_at(&mut w, expires);
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Failed, Some(EXPIRED))
    );
    assert!(!(w.r.machine.state.component.head.open_jobs).contains("j0-1-0"));
    assert!(
        w.record("j0-1-0:s0.0").cancel_requested,
        "the step goes on running"
    );
}

/// The ids of job `j1`'s own files that `jobFiles` lists.
fn job_files(w: &World) -> Vec<String> {
    let rows = w.r.machine.state.component.tables.job_files();
    let listed = rows.find("job", &[KeyPart::Str("j0-1-0".into())], None, None);
    listed.into_iter().map(|(id, _)| id).collect()
}

fn job_runs_left(w: &World) -> usize {
    let rows = w.r.machine.state.component.tables.job_runs();
    rows.find("job", &[KeyPart::Str("j0-1-0".into())], None, None)
        .len()
}

fn refs(w: &World, id: &str) -> u64 {
    let blobs = &w.r.machine.state.component.blobs.records;
    blobs[&parse_hex32(id).unwrap()].refs
}

fn finished_with(w: &mut World, list: &Value) {
    end_tick(w, T0, list, vec![file_mark(4)]);
    assert_ne!(job(w).state, JobState::Running);
}

#[test]
fn an_ended_jobs_runs_and_files_go_at_a_sweep_and_its_slimmed_row_after_the_keep_window() {
    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let files = job_files(&w);
    assert_eq!(files.len(), 3, "the yaml, its input and tick 0's output");
    assert!(files.iter().all(|id| refs(&w, id) == 1));
    assert!(queued(&w, "j0-1-0"));
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    assert!(
        w.r.machine.sweep_due(at),
        "a job to release makes a sweep due"
    );

    sweep_at(&mut w, at);
    assert!(job_files(&w).is_empty());
    assert!(
        files.iter().all(|id| refs(&w, id) == 0),
        "each file goes idle"
    );
    assert_eq!(job_runs_left(&w), 0);
    assert!(!w.r.machine.has_releasing());
    let slim = job(&w);
    assert_eq!(slim.state, JobState::Finished);
    assert!(slim.methods.is_empty() && slim.inputs.is_empty());

    let gone = job(&w).ended_ms + JOB_KEEP_MS;
    assert!(status(&w).is_some(), "the slimmed row still answers");
    sweep_at(&mut w, gone - 1);
    assert!(w.r.machine.job("j0-1-0").is_some());
    sweep_at(&mut w, gone);
    assert!(w.r.machine.job("j0-1-0").is_none());
    assert!(status(&w).is_none(), "jobs.status answers NO_SUCH_JOB");
}

#[test]
fn a_slimmed_jobs_receipt_rows_go_a_bounded_page_per_sweep_and_its_row_after_the_last() {
    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let mut at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    let mut proofs = w.r.machine.state.component.tables.job_receipt_proofs();
    let at_job = [KeyPart::Str("j0-1-0".into())];
    let (_, proof) = proofs
        .under(&at_job)
        .into_iter()
        .next()
        .expect("tick 0's proof");
    for i in 0..5_000 {
        let _new = proofs.insert(("j0-1-0".into(), format!("p{i}")), proof.clone());
    }
    at += JOB_KEEP_MS;
    let mut seen = vec![receipt_rows(&w)];
    while w.r.machine.job("j0-1-0").is_some() && seen.len() < 20 {
        sweep_at(&mut w, at);
        seen.push(receipt_rows(&w));
        at += SWEEP_EVERY_MS;
    }
    assert!(
        seen.windows(2).all(|p| p[0] - p[1] <= JOB_RELEASE_STEP),
        "{seen:?}"
    );
    assert_eq!(*seen.last().unwrap(), 0, "{seen:?}");
    assert!(w.r.machine.job("j0-1-0").is_none());
}

/// How many rows job `j0-1-0` keeps for its receipt: files, proofs, attestations and pins.
fn receipt_rows(w: &World) -> usize {
    let tables = &w.r.machine.state.component.tables;
    let at = [KeyPart::Str("j0-1-0".into())];
    tables.job_receipt_files().under(&at).len()
        + tables.job_receipt_proofs().under(&at).len()
        + tables.job_receipt_keys().under(&at).len()
        + tables.job_pins().under(&at).len()
}

#[test]
fn an_ended_jobs_receipt_rows_and_pins_go_with_its_slimmed_row_after_the_keep_window() {
    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let pin_key = (
        "j0-1-0".to_owned(),
        "com.test.load".to_owned(),
        "1.0.0".to_owned(),
    );
    let pin = JobPin {
        package: "com.test.load".into(),
        version: "1.0.0".into(),
        refused: false,
        by_org: false,
        compute: "ef".repeat(32),
        methods: BTreeMap::from([("m".to_owned(), RUNNER_CAPS)]),
    };
    let _new =
        w.r.machine
            .state
            .component
            .tables
            .job_pins()
            .insert(pin_key.clone(), pin);
    let sealed = receipt_rows(&w);
    assert!(sealed > 1, "the receipt's rows were sealed");
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert!(
        w.r.machine.job_receipt_source("j0-1-0", true).is_ok(),
        "the slimmed row still answers a receipt"
    );
    assert_eq!(receipt_rows(&w), sealed);
    let slim = w.r.machine.state.component.tables.job_pins().get(&pin_key);
    assert!(
        slim.unwrap().methods.is_empty(),
        "a pin keeps its hash only"
    );

    let gone = job(&w).ended_ms + JOB_KEEP_MS;
    sweep_at(&mut w, gone - 1);
    assert_eq!(receipt_rows(&w), sealed);
    sweep_at(&mut w, gone);
    assert!(w.r.machine.job("j0-1-0").is_none());
    assert_eq!(receipt_rows(&w), 0, "no receipt row outlives the job's row");
    assert_eq!(
        w.r.machine.job_receipt_source("j0-1-0", true),
        Err(Unready::NoSuchJob)
    );
}

/// The caller's `jobs.release` of `j0-1-0`.
fn release(w: &mut World, caller: Caller) {
    let change = JobChange::Release {
        job: "j0-1-0".into(),
    };
    call_with(w, caller, None, vec![change]);
}

fn failed_with_reason(w: &mut World) {
    edit_job(w, |j| {
        j.state = JobState::Failed;
        j.reason = Some("RUNNER_FAILED".into());
    });
}

#[test]
fn a_jobs_receipt_state_and_reason_stay_ninety_days_released_or_not() {
    for release_at in [None, Some(false), Some(true)] {
        let mut w = submitted(None);
        finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
        failed_with_reason(&mut w);
        let sealed = receipt_rows(&w);
        if release_at == Some(false) {
            release(&mut w, person());
        }
        let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
        sweep_at(&mut w, at);
        if release_at == Some(true) {
            release(&mut w, person());
        }
        assert_eq!(job(&w).released, release_at.is_some(), "{release_at:?}");
        let window = u64::from(w.r.machine.result_days()) * DAY_MS;
        let ended = job(&w).ended_ms;
        for later in [window + 1, JOB_KEEP_MS - 1] {
            sweep_at(&mut w, ended + later);
            let kept = status(&w).expect("jobs.status keeps answering");
            assert_eq!(kept.state, calimero_app_host::JobState::Failed);
            assert_eq!(job(&w).reason.as_deref(), Some("RUNNER_FAILED"));
            assert!(w.r.machine.job_receipt_source("j0-1-0", true).is_ok());
            assert_eq!(receipt_rows(&w), sealed, "{release_at:?} {later}");
        }
        sweep_at(&mut w, ended + JOB_KEEP_MS);
        assert!(status(&w).is_none(), "{release_at:?}");
        assert_eq!(receipt_rows(&w), 0, "{release_at:?}");
    }
}

#[test]
fn a_release_by_anyone_but_the_submitter_or_of_a_running_job_is_dropped() {
    let mut w = submitted(None);
    release(&mut w, person());
    assert!(!job(&w).released, "a running job is not released");
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let other = Caller::Account {
        account: "bob".into(),
    };
    for caller in [other, Caller::System, Caller::Public] {
        release(&mut w, caller);
        assert!(!job(&w).released);
    }
    release(&mut w, person());
    assert!(job(&w).released);
}

#[test]
fn a_second_release_changes_nothing() {
    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    release(&mut w, person());
    let record = job(&w);
    release(&mut w, person());
    assert_eq!(job(&w), record);
}

#[test]
fn a_kept_jobs_drop_time_is_a_row_of_its_own_index_and_the_head_keeps_only_a_count() {
    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    assert_eq!(job(&w).slim_until_ms, 0, "not slimmed yet");
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    let until = job(&w).ended_ms + JOB_KEEP_MS;
    assert_eq!(job(&w).slim_until_ms, until);
    assert_eq!(kept(&w), 1);
    let jobs = w.r.machine.state.component.tables.jobs();
    let first = jobs.first("slim", &[]).map(|(id, j)| (id, j.slim_until_ms));
    assert_eq!(first, Some(("j0-1-0".to_owned(), until)));
    assert!(!w.r.machine.sweep_due(until - 1) || w.r.machine.sweep_due(until));
    sweep_at(&mut w, until);
    assert!(jobs.first("slim", &[]).is_none());
    assert_eq!(kept(&w), 0);
}

#[test]
fn a_sweep_drops_at_most_its_step_of_a_kept_jobs_receipt_rows_and_its_row_goes_last() {
    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    let file = |i: usize| SealedFile {
        name: format!("f{i}"),
        file: FileRef {
            id: "ab".repeat(32),
            size: 1,
            sha256: "cd".repeat(32),
        },
    };
    let mut rows = w.r.machine.state.component.tables.job_receipt_files();
    for i in 0..JOB_RELEASE_STEP + 44 {
        let _new = rows.insert(
            ("j0-1-0".to_owned(), FILE_DELIVERY, 1_000 + i as u32),
            file(i),
        );
    }
    let total = receipt_rows(&w);
    let gone = at + JOB_KEEP_MS;
    sweep_at(&mut w, gone);
    assert_eq!(receipt_rows(&w), total - JOB_RELEASE_STEP);
    assert!(
        w.r.machine.job("j0-1-0").is_some(),
        "its row waits for the rest"
    );
    assert!(w.r.machine.sweep_due(gone + SWEEP_EVERY_MS), "still due");
    sweep_at(&mut w, gone + SWEEP_EVERY_MS);
    assert_eq!(receipt_rows(&w), 0);
    assert!(w.r.machine.job("j0-1-0").is_none());
    assert_eq!(kept(&w), 0);
}

fn queued(w: &World, job: &str) -> bool {
    w.r.machine
        .state
        .component
        .tables
        .job_releasing()
        .get(job)
        .is_some()
}

/// How many ended jobs the person who submits in these tests keeps rows of.
fn kept(w: &World) -> u32 {
    let tables = &w.r.machine.state.component.tables;
    tables
        .kept_jobs()
        .get(person().account().unwrap())
        .unwrap_or(0)
}

fn status(w: &World) -> Option<calimero_app_host::JobStatus> {
    w.r.machine.runs_provider(None).job("j0-1-0").unwrap()
}

#[test]
fn a_sweep_releases_at_most_its_step_of_rows_and_stays_due_until_the_job_is_released() {
    let mut w = submitted(None);
    let extra = JOB_RELEASE_STEP + 44;
    for i in 0..extra {
        let row = (format!("{i:064x}"), "j0-1-0".to_owned());
        let _new = (w.r.machine.state.component.tables.job_files()).insert(row.0, row.1);
    }
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let rows = job_files(&w).len() + job_runs_left(&w);
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert_eq!(
        job_files(&w).len() + job_runs_left(&w),
        rows - JOB_RELEASE_STEP
    );
    assert!(
        w.r.machine.sweep_due(at + SWEEP_EVERY_MS),
        "still releasing"
    );
    sweep_at(&mut w, at + SWEEP_EVERY_MS);
    assert!(job_files(&w).is_empty());
    assert!(!w.r.machine.has_releasing());
}

#[test]
fn ending_a_job_reads_none_of_its_ended_runs() {
    let reads = |ended: usize| {
        let mut w = submitted(None);
        let mut rows = w.r.machine.state.component.tables.job_runs();
        let mut done = rows.get(T0).unwrap();
        done.state = RunState::Done;
        for i in 0..ended {
            let _new = rows.insert(format!("j0-1-0:old{i}"), done.clone());
        }
        let store = w.r.machine.state.component.tables.store().clone();
        let before = store.reads();
        w.r.machine.cancel_running("j0-1-0", 1).unwrap();
        let read = store.reads() - before;
        assert!(rows.get(T0).unwrap().cancel_requested);
        read
    };
    assert_eq!(reads(2_000), reads(1));
}

#[test]
fn ended_jobs_two_sweeps_of_rows_deep_are_released_a_minute_after_their_first_sweep() {
    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let ended = job(&w);
    for i in 1..2 * JOB_RELEASE_STEP / (1 + JOB_SLIM_ROWS) - 8 {
        let id = format!("j{i}");
        let c = &mut w.r.machine.state.component;
        let _new = c.tables.jobs().insert(
            id.clone(),
            Job {
                id: id.clone(),
                ..ended.clone()
            },
        );
        let _new = c.tables.job_files().insert(format!("{i:064x}"), id.clone());
        let _new = c.tables.job_releasing().insert(id, 0);
    }
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert!(
        w.r.machine.sweep_due(at + RELEASE_EVERY_MS),
        "jobs left to release make the next sweep due a minute on"
    );
    sweep_at(&mut w, at + RELEASE_EVERY_MS);
    assert!(!w.r.machine.has_releasing());
}

#[test]
fn an_ended_job_with_a_delivery_pending_is_released_only_once_the_delivery_ends() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [
        { "deliver": { "file": file_mark(4).id, "name": "out.csv" } },
        { "finish": {} },
    ] });
    finished_with(&mut w, &list);
    assert!(!queued(&w, "j0-1-0"));
    let ts = w.r.machine.state.component.head.last_ts_ms + 1;
    let done = json!({ "op": "componentJobDeliveryDone",
        "args": { "job": "j0-1-0", "index": 0, "code": "TIMEOUT", "ts_ms": ts } });
    w.last += 1;
    let a = w.r.apply(w.last, &raw_entry(&done));
    assert!(a.status == Status::Ok, "{a:?}");
    assert!(queued(&w, "j0-1-0"));
}

#[test]
fn a_running_jobs_rows_are_never_released_even_once_its_deliveries_end() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [
        { "deliver": { "file": file_mark(4).id, "name": "out.csv" } },
    ] });
    end_tick(&mut w, T0, &list, vec![file_mark(4)]);
    assert_eq!(job(&w).state, JobState::Running);
    let ts = w.r.machine.state.component.head.last_ts_ms + 1;
    let done = json!({ "op": "componentJobDeliveryDone",
        "args": { "job": "j0-1-0", "index": 0, "code": "TIMEOUT", "ts_ms": ts } });
    w.last += 1;
    let a = w.r.apply(w.last, &raw_entry(&done));
    assert!(a.status == Status::Ok, "{a:?}");
    let files = job_files(&w);
    assert!(!files.is_empty());
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert_eq!(job(&w).state, JobState::Running);
    assert!(!w.r.machine.has_releasing());
    assert_eq!(job_files(&w), files);
}

/// What the forgotten files `ids` give back once collected.
fn refunded(w: &World, ids: &[String]) -> u64 {
    let queued = &w.r.machine.state.component.head.collect_files;
    ids.iter().filter_map(|id| queued.get(id)).sum()
}

/// What job `j0-1-0`'s files give back once it finished, was released and they idled past their
/// time, its submit charged `charged`.
fn refunded_after_release(charged: u64) -> u64 {
    let mut w = world();
    let change = charging(submit_of("j0-1-0", submission()), charged);
    call_with(&mut w, person(), None, vec![change]);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    let files = job_files(&w);
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert!(job_files(&w).is_empty());
    sweep_at(&mut w, at + BLOB_IDLE_MS + SWEEP_EVERY_MS);
    refunded(&w, &files)
}

/// What the collect queue gives back for job `j0-1-0` itself, past its files.
fn dropped(w: &World) -> u64 {
    let queued = &w.r.machine.state.component.head.collect_files;
    queued.get("job-drop:j0-1-0").copied().unwrap_or_default()
}

#[test]
fn an_output_two_steps_both_charged_for_is_kept_once_and_the_other_charge_given_back() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [
        { "start": { "step": "a", "method": "step", "args": {}, "inputs": [] } },
        { "start": { "step": "b", "method": "step", "args": {}, "inputs": [] } },
    ] });
    end_tick(&mut w, T0, &list, vec![]);
    let out = file_mark(7);
    for run in ["j0-1-0:s0.0", "j0-1-0:s0.1"] {
        let mut entry = tick_final(&mut w, run, b"", vec![out.clone()], None);
        entry.charged = out.size;
        assert!(w.finish(entry).status == Status::Ok);
    }
    assert_eq!(dropped(&w), out.size, "the second copy's charge");

    let mut w = submitted(None);
    end_tick(&mut w, T0, &list, vec![]);
    let mut entry = tick_final(&mut w, "j0-1-0:s0.0", b"", vec![out.clone()], None);
    entry.charged = out.size;
    assert!(w.finish(entry).status == Status::Ok);
    let entry = tick_final(&mut w, "j0-1-0:s0.1", b"", vec![out.clone()], None);
    assert!(w.finish(entry).status == Status::Ok);
    assert_eq!(
        dropped(&w),
        0,
        "an output the job held already was not charged"
    );
}

#[test]
fn two_refunds_queued_for_one_job_before_a_collect_both_come_back() {
    let mut w = submitted(None);
    w.r.machine.refund_job("j0-1-0", 5);
    w.r.machine.refund_job("j0-1-0", 7);
    assert_eq!(dropped(&w), 12);
    let queued = &w.r.machine.state.component.head.collect;
    assert_eq!(
        queued.iter().filter(|id| *id == "job-drop:j0-1-0").count(),
        1
    );
}

#[test]
fn a_jobs_output_charges_and_refunds_net_to_zero_and_never_below() {
    let mut w = submitted(None);
    let start = |step: &str| json!({ "start": { "step": step, "method": "step", "args": {}, "inputs": [] } });
    let list = json!({ "v": 1, "commands": [start("a"), start("b"), start("c")] });
    end_tick(&mut w, T0, &list, vec![]);
    let out = file_mark(7);
    let mut charged = 0;
    // Two leaders staged the same bytes and charged both; a third staged them once held.
    for (run, c) in [
        ("j0-1-0:s0.0", out.size),
        ("j0-1-0:s0.1", out.size),
        ("j0-1-0:s0.2", 0),
    ] {
        let mut entry = tick_final(&mut w, run, b"", vec![out.clone()], None);
        entry.charged = c;
        charged += c;
        assert!(w.finish(entry).status == Status::Ok);
    }
    finished_with_tick(&mut w, "j0-1-0:t1");
    let files = job_files(&w);
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    sweep_at(&mut w, at + BLOB_IDLE_MS + SWEEP_EVERY_MS);
    assert_eq!(refunded(&w, &files) + dropped(&w), charged);
}

fn finished_with_tick(w: &mut World, run: &str) {
    end_tick(
        w,
        run,
        &json!({ "v": 1, "commands": [{ "finish": {} }] }),
        vec![],
    );
    assert_ne!(job(w).state, JobState::Running);
}

#[test]
fn a_released_jobs_files_give_back_what_its_submit_and_its_ticks_charged_and_no_more() {
    let w = world();
    let charged = copy_bytes(&w.r.machine.state.component.blobs.records, &submission());
    let output = file_mark(4).size;
    assert_eq!(refunded_after_release(charged), charged + output);
    assert_eq!(
        refunded_after_release(0),
        output,
        "a copy its submit did not charge gives back nothing"
    );
}

/// A job submitted under `bob` while an app handed on to `carol` ends cancelled, its active runs
/// told to stop; a job of the new owner is left alone.
#[test]
fn an_app_transfer_cancels_the_running_jobs_of_the_old_owner() {
    let mut w = submitted(None);
    assert_eq!(job(&w).owner, "bob");
    let ts = w.r.machine.state.component.head.last_ts_ms + 1;
    let to = |owner: &str| json!({ "op": "componentJobsTransferred", "args": { "owner": owner, "ts_ms": ts } });
    for owner in ["bob", "carol"] {
        w.last += 1;
        let a = w.r.apply(w.last, &raw_entry(&to(owner)));
        assert!(a.status == Status::Ok, "{a:?}");
        let j = job(&w);
        let expected = (owner == "carol").then_some(APP_TRANSFERRED.to_owned());
        assert_eq!(j.reason, expected, "transferred to {owner}");
        let open = (w.r.machine.state.component.head.open_jobs).contains("j0-1-0");
        assert_eq!(open, owner == "bob");
    }
    let j = job(&w);
    assert_eq!(j.state, JobState::Cancelled);
    assert!(
        w.record(T0).cancel_requested,
        "its active run is told to stop"
    );
}

/// An attempt that names an owner other than the job's is never assigned: the job ends.
#[test]
fn no_run_of_a_job_is_assigned_under_another_owner_than_its_submit() {
    let mut w = submitted(None);
    let attempt = |owner: &str| {
        serde_json::from_value::<AttemptEntry>(json!({
            "run": T0, "attempt": 1, "node": 4, "jobKey": "ab".repeat(32),
            "assignmentDigest": "cd".repeat(32), "tsMs": 1, "owner": owner,
        }))
        .unwrap()
    };
    let a = w.push(&ComponentCmd::ComputeAttempt(Box::new(attempt("carol"))));
    assert!(a.status != Status::Ok, "{a:?}");
    assert!(w.record(T0).attempts.is_empty(), "nothing was assigned");
    let j = job(&w);
    assert_eq!(
        (j.state, j.reason.as_deref()),
        (JobState::Cancelled, Some(APP_TRANSFERRED))
    );
}

/// An attempt that names no owner is refused like one that names another: the job ends.
#[test]
fn an_attempt_of_a_job_run_that_names_no_owner_is_refused_and_ends_the_job() {
    let mut w = submitted(None);
    let attempt = serde_json::from_value::<AttemptEntry>(json!({
        "run": T0, "attempt": 1, "node": 4, "jobKey": "ab".repeat(32),
        "assignmentDigest": "cd".repeat(32), "tsMs": 1, "owner": "",
    }))
    .unwrap();
    let a = w.push(&ComponentCmd::ComputeAttempt(Box::new(attempt)));
    assert!(a.status != Status::Ok, "{a:?}");
    assert!(w.record(T0).attempts.is_empty(), "nothing was assigned");
    assert_eq!(job(&w).reason.as_deref(), Some(APP_TRANSFERRED));
}

/// A submit the leader named no owner for is dropped: a job without one cannot be receipted.
#[test]
fn a_submit_that_names_no_owner_is_dropped() {
    let mut w = world();
    let mut change = submit_of("j0-1-0", submission());
    if let JobChange::Submit { owner, .. } = &mut change {
        owner.clear();
    }
    call_with(&mut w, person(), None, vec![change]);
    assert!(w.r.machine.job("j0-1-0").is_none());
}

fn finish_list() -> Value {
    json!({ "v": 1, "commands": [{ "finish": {} }] })
}

/// Ada submits and ends jobs `j0-1-0`..`j0-<n>-0`; each finishes at its first tick.
fn ada_ends_jobs(w: &mut World, n: usize) {
    for i in 1..=n {
        let id = format!("j0-{i}-0");
        call_with(w, person(), None, vec![submit_of(&id, submission())]);
        assert!(w.r.machine.job(&id).is_some(), "{id} was not submitted");
        end_tick(w, &format!("{id}:t0"), &finish_list(), vec![file_mark(4)]);
        assert_ne!(w.r.machine.job(&id).unwrap().state, JobState::Running);
    }
}

fn bob() -> Caller {
    Caller::Account {
        account: "bob".into(),
    }
}

fn set_kept(w: &World, caller: &Caller, n: u32) {
    let tables = &w.r.machine.state.component.tables;
    let _new = tables
        .kept_jobs()
        .insert(caller.account().unwrap().to_owned(), n);
}

#[test]
fn one_accounts_kept_jobs_do_not_lock_another_account_out_of_the_app() {
    let mut w = world();
    let cap = calimero_app_host::MAX_KEPT_JOBS_PER_SUBMITTER as u32;
    set_kept(&w, &person(), cap - 3);
    ada_ends_jobs(&mut w, 3);
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert_eq!(kept(&w), cap, "ada's three slimmed");
    call_with(&mut w, bob(), None, vec![submit_of("j0-9-0", submission())]);
    assert!(
        w.r.machine.job("j0-9-0").is_some(),
        "bob keeps none and may submit"
    );
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-8-0", submission())],
    );
    assert!(w.r.machine.job("j0-8-0").is_none(), "ada is at her own cap");
}

#[test]
fn releasing_a_kept_job_frees_no_slot_of_the_submitters_cap() {
    let mut w = world();
    let cap = calimero_app_host::MAX_KEPT_JOBS_PER_SUBMITTER as u32;
    set_kept(&w, &person(), cap - 1);
    ada_ends_jobs(&mut w, 1);
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert_eq!(kept(&w), cap);
    release(&mut w, person());
    sweep_at(&mut w, at + SWEEP_EVERY_MS);
    assert_eq!(
        kept(&w),
        cap,
        "a released job holds its slot for the full keep window"
    );
    sweep_at(&mut w, at + JOB_KEEP_MS);
    assert_eq!(
        kept(&w),
        cap - 1,
        "the slot comes back when its 90 days pass"
    );
}

#[test]
fn apply_bounds_the_endings_one_entry_records_like_the_host_core() {
    let per = calimero_app_host::MAX_JOB_ENDINGS_PER_CALL;
    let mut w = world();
    ada_ends_jobs(&mut w, per + 1);
    let changes: Vec<JobChange> = (1..=per + 1)
        .map(|i| JobChange::Release {
            job: format!("j0-{i}-0"),
        })
        .collect();
    call_with(&mut w, person(), None, changes);
    let released = |i: usize| w.r.machine.job(&format!("j0-{i}-0")).unwrap().released;
    assert_eq!((1..=per + 1).filter(|i| released(*i)).count(), per);
    assert!(
        released(per) && !released(per + 1),
        "the first are kept, the extras dropped"
    );
}

#[test]
fn slimming_jobs_deletes_at_most_the_sweeps_row_step_of_step_rows() {
    let jobs = 5;
    let mut w = world();
    ada_ends_jobs(&mut w, jobs);
    for i in 1..=jobs {
        for n in 0..MAX_TICK_STARTS {
            let key = (format!("j0-{i}-0"), 0u32, u32::try_from(n).unwrap());
            let row = StepRow {
                job: key.0.clone(),
                step: format!("s{n}"),
                method: String::new(),
                run: format!("j0-{i}-0:s0.{n}"),
                end: None,
                fail_fast: None,
            };
            let _new =
                w.r.machine
                    .state
                    .component
                    .tables
                    .job_steps()
                    .insert(key, row);
        }
    }
    let rows = |w: &World| {
        let t = &w.r.machine.state.component.tables;
        t.job_steps().under(&[]).len()
            + t.job_files().under(&[]).len()
            + t.job_runs().under(&[]).len()
    };
    let before = rows(&w);
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    let removed = before - rows(&w);
    assert!(
        removed <= JOB_RELEASE_STEP,
        "one sweep deleted {removed} rows"
    );
    for k in 1..=10 {
        sweep_at(&mut w, at + k * RELEASE_EVERY_MS);
    }
    assert_eq!(rows(&w), 0, "later sweeps finish the rest");
    assert_eq!(kept(&w), u32::try_from(jobs).unwrap());
}

#[test]
fn a_sweep_with_a_large_release_backlog_reads_at_most_its_budget() {
    let mut w = submitted(None);
    finished_with(&mut w, &finish_list());
    let ended = job(&w);
    let backlog = 5 * JOB_RELEASE_STEP;
    for i in 1..backlog {
        let id = format!("j{i}");
        let c = &mut w.r.machine.state.component;
        let _new = c.tables.jobs().insert(
            id.clone(),
            Job {
                id: id.clone(),
                ..ended.clone()
            },
        );
        let _new = c.tables.job_releasing().insert(id, 0);
    }
    let store = w.r.machine.state.component.tables.store().clone();
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    let before = store.reads();
    sweep_at(&mut w, at);
    let read = store.reads() - before;
    let left =
        w.r.machine
            .state
            .component
            .tables
            .job_releasing()
            .under(&[])
            .len();
    assert!(
        read <= JOB_RELEASE_STEP as u64,
        "one sweep read {read} rows"
    );
    assert!(left > backlog - JOB_RELEASE_STEP, "{left} still queued");
}

#[test]
fn a_job_with_nothing_to_release_is_slimmed_behind_many_ended_jobs_with_active_runs() {
    let mut w = submitted(None);
    let run = w.record(T0);
    cancel(&mut w, person());
    assert!(
        w.record(T0).state.is_active(),
        "the cancelled job's run is still active"
    );
    let ended = job(&w);
    let c = &mut w.r.machine.state.component;
    let stuck = JOB_RELEASE_STEP / JOB_SLIM_ROWS + 10;
    for id in (0..stuck)
        .map(|i| format!("a{i:03}"))
        .chain(["z".to_owned()])
    {
        let _new = c.tables.jobs().insert(
            id.clone(),
            Job {
                id: id.clone(),
                ..ended.clone()
            },
        );
        let _new = c.tables.job_releasing().insert(id.clone(), 0);
        if id != "z" {
            let record = RunRecord {
                run: format!("{id}:t0"),
                job: Some(id.clone()),
                ..run.clone()
            };
            let _new = c.tables.job_runs().insert(record.run.clone(), record);
        }
    }
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert!(
        !queued(&w, "z"),
        "z has no runs or files left and is not slimmed"
    );
    assert!(w.r.machine.job("z").unwrap().slim_until_ms != 0);
}

fn kept_of(w: &World, who: &Caller) -> u32 {
    let account = who.account().unwrap();
    w.r.machine
        .state
        .component
        .tables
        .kept_jobs()
        .get(account)
        .unwrap_or(0)
}

fn slimmed_of(w: &World, who: &Caller) -> u32 {
    let account = who.account().unwrap();
    let rows = w.r.machine.state.component.tables.jobs().under(&[]);
    let n = rows
        .into_iter()
        .filter(|(_, j)| j.slim_until_ms != 0 && j.principal.account() == Some(account))
        .count();
    u32::try_from(n).unwrap()
}

fn assert_counts_match(w: &World, at: &str) {
    for who in [person(), bob()] {
        assert_eq!(kept_of(w, &who), slimmed_of(w, &who), "{at}: {who:?}");
    }
}

#[test]
fn the_kept_count_equals_the_slimmed_rows_through_every_sweep_until_all_are_gone() {
    let mut w = world();
    ada_ends_jobs(&mut w, 6);
    call_with(
        &mut w,
        bob(),
        None,
        vec![submit_of("j0-20-0", submission())],
    );
    assert!(
        w.r.machine.job("j0-20-0").is_some(),
        "j0-20-0 was not submitted"
    );
    end_tick(&mut w, "j0-20-0:t0", &finish_list(), vec![file_mark(4)]);
    let release = JobChange::Release {
        job: "j0-3-0".into(),
    };
    call_with(&mut w, person(), None, vec![release]);
    let start = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    for k in 0..12 {
        sweep_at(&mut w, start + k * RELEASE_EVERY_MS);
        assert_counts_match(&w, &format!("release sweep {k}"));
    }
    assert_eq!(kept_of(&w, &person()), 6);
    assert_eq!(kept_of(&w, &bob()), 1);
    for k in 0..12 {
        sweep_at(&mut w, start + JOB_KEEP_MS + k * RELEASE_EVERY_MS);
        assert_counts_match(&w, &format!("removal sweep {k}"));
    }
    assert_eq!(kept_of(&w, &person()) + kept_of(&w, &bob()), 0);
    let t = &w.r.machine.state.component.tables;
    assert!(
        t.kept_jobs().under(&[]).is_empty(),
        "no keptJobs row is left"
    );
    assert!(t.job_releasing().under(&[]).is_empty());
}

#[test]
fn a_runner_that_read_a_closed_origin_fails_with_the_nodes_code_never_its_own_text() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [{ "fail": { "reason": "secret" } }] });
    let mut entry = tick_final(&mut w, T0, list.to_string().as_bytes(), vec![], None);
    entry.origins.closed = true;
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(job(&w).state, JobState::Failed);
    assert_eq!(job(&w).reason.as_deref(), Some(RUNNER_FAILED));
}

#[test]
fn the_host_reads_why_a_job_ended_from_its_record() {
    let mut w = submitted(None);
    assert_eq!(status(&w).unwrap().reason, None);
    let expires = job(&w).expires_ms;
    sweep_at(&mut w, expires);
    assert_eq!(status(&w).unwrap().reason.as_deref(), Some(EXPIRED));
}

const RESUMED: &str = "j0-9-0";

type Build = Box<dyn Fn() -> World>; // a world a resume case starts from

fn resume_of(of: &str, max_usage: Option<Units>) -> JobChange {
    resume_as(RESUMED, of, max_usage, false)
}

fn resume_as(job: &str, of: &str, max_usage: Option<Units>, by_owner: bool) -> JobChange {
    JobChange::Resume {
        job: job.into(),
        of: of.into(),
        max_usage,
        by_owner,
        release: super::jobs::RELEASE.into(),
        owner: "bob".into(),
    }
}

fn failed_job() -> World {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [{ "fail": { "reason": "boom" } }] });
    end_tick(&mut w, T0, &list, vec![file_mark(4)]);
    assert_eq!(job(&w).state, JobState::Failed);
    w
}

fn resumed(w: &World) -> Option<Job> {
    w.r.machine.job(RESUMED)
}

/// Job `j0-1-0`: tick 0 starts `a` and `b`; `a` ends done with file 5, `b` fails, tick 1 fails.
fn half_done() -> World {
    half_done_in(submitted(None))
}

fn half_done_in(mut w: World) -> World {
    let start = |s: &str| json!({ "start": { "step": s, "method": "step" } });
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": [start("a"), start("b")] }),
        vec![],
    );
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", vec![file_mark(5)]);
    fail_step(&mut w, "j0-1-0:s0.1");
    let list = json!({ "v": 1, "commands": [{ "fail": { "reason": "b" } }] });
    end_tick(&mut w, "j0-1-0:t1", &list, vec![]);
    assert_eq!(job(&w).state, JobState::Failed);
    w
}

fn record_of(w: &World, id: &str) -> Option<crate::component::blobs::BlobRecord> {
    let raw = crate::component::parse_hex32(id)?;
    w.r.machine.state.component.blobs.records.get(&raw).cloned()
}

#[test]
fn a_resume_starts_a_new_job_from_an_ended_one_with_its_runner_pins_and_files() {
    let lower = Units {
        fuel: 400,
        wall_ms: 30_000,
    };
    for ended in [failed_job as fn() -> World, || {
        let mut w = submitted(None);
        cancel(&mut w, person());
        w
    }] {
        let mut w = ended();
        edit_job(&mut w, |j| j.expires_ms = 5);
        let old = job(&w);
        call_with(
            &mut w,
            person(),
            None,
            vec![resume_of("j0-1-0", Some(lower))],
        );
        let new = resumed(&w).expect("no resumed job");
        assert_eq!(new.state, JobState::Running);
        assert_eq!(
            (new.runner.as_str(), &new.methods),
            (old.runner.as_str(), &old.methods)
        );
        assert_eq!(new.release, old.release);
        assert_eq!(new.principal, person(), "the resuming caller's");
        assert_eq!(new.budget.max, lower, "the caller's stated budget, lowered");
        assert_eq!(new.resumed_from.as_deref(), Some("j0-1-0"));
        assert_eq!(
            new.expires_ms,
            new.created_ts_ms + MAX_JOB_LIFE_MS,
            "a life of its own, never the old job's"
        );
        assert_ne!(new.expires_ms, old.expires_ms);
        assert_eq!(new.yaml.sha256, old.yaml.sha256);
        assert_ne!(
            new.yaml.id, old.yaml.id,
            "a file of its own, keyed by the new job"
        );
        assert_eq!(new.inputs.len(), old.inputs.len());
        let first = format!("{RESUMED}:t{}", old.ticks + 1);
        assert_eq!(w.record(&first).inputs, std::slice::from_ref(&new.yaml));
        assert_eq!(
            args_of(&w, &first),
            json!({ "tick": old.ticks + 1, "state": false, "steps": [], "inherited": [] }),
        );
        let old_now = job(&w);
        assert_eq!(old_now.resumed_by.as_deref(), Some(RESUMED));
        assert_eq!(old_now.state, old.state);
        let c = &w.r.machine.state.component;
        assert!(c.head.open_jobs.contains(RESUMED));
        assert!(
            c.tables.job_releasing().get("j0-1-0").is_some(),
            "the old job's release starts"
        );
    }
}

#[test]
fn a_resume_inherits_the_done_steps_and_their_outputs_and_reruns_the_rest() {
    let mut w = half_done();
    let out = file_mark(5);
    let old_file = job_file_id("j0-1-0", &out.id);
    let before = record_of(&w, &old_file).expect("a's output");
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    let new = resumed(&w).expect("no resumed job");
    assert_eq!((new.ticks, new.runs, new.kept_outputs), (4, 2, 1));
    let rows = w.r.machine.job_steps(RESUMED, 0);
    assert_eq!(rows.len(), 1, "only the done step");
    assert_eq!(rows[0].step, "a");
    assert_eq!(rows[0].run, "j0-1-0:s0.0", "the run that made it");
    assert_eq!(
        args_of(&w, "j0-9-0:t3"),
        json!({ "tick": 3, "state": false, "steps": [], "inherited": ["a"] })
    );
    let new_file = job_file_id(RESUMED, &out.id);
    let moved = record_of(&w, &new_file).expect("the new job's file");
    assert_eq!(
        moved.uncharged, before.uncharged,
        "the charge moves with it"
    );
    assert!(
        record_of(&w, &old_file).unwrap().uncharged,
        "the old copy gives nothing back"
    );
    let selector = json!({ "outputsOf": { "step": "a" } });
    let list = json!({ "v": 1, "commands": [{ "start": { "step": "c", "method": "step", "inputs": [selector] } }] });
    end_tick(&mut w, "j0-9-0:t3", &list, vec![]);
    let ids: Vec<String> = w
        .record("j0-9-0:s3.0")
        .inputs
        .iter()
        .map(|i| i.id.clone())
        .collect();
    assert_eq!(ids, [new_file]);
}

#[test]
fn a_resume_of_a_resume_inherits_both_jobs_done_steps_and_its_receipt_lists_them_apart() {
    let mut w = half_done();
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    let start = json!({ "v": 1, "commands": [{ "start": { "step": "c", "method": "step" } }] });
    end_tick(&mut w, "j0-9-0:t3", &start, vec![]);
    let _done = end_done(&mut w, "j0-9-0:s3.0", b"\"ok\"", vec![file_mark(6)]);
    let fail = json!({ "v": 1, "commands": [{ "fail": { "reason": "d" } }] });
    end_tick(&mut w, "j0-9-0:t4", &fail, vec![]);
    let again = resume_as("j0-9-1", RESUMED, None, false);
    call_with(&mut w, person(), None, vec![again]);
    let c = w.r.machine.job("j0-9-1").expect("no second resume");
    assert_eq!(c.resumed_from.as_deref(), Some(RESUMED));
    assert_eq!(
        args_of(&w, &format!("j0-9-1:t{}", c.ticks - 1))["inherited"],
        json!(["a", "c"])
    );
    let finish = json!({ "v": 1, "commands": [{ "finish": {} }] });
    end_tick(&mut w, &format!("j0-9-1:t{}", c.ticks - 1), &finish, vec![]);
    let source =
        w.r.machine
            .job_receipt_source("j0-9-1", false)
            .expect("a receipt");
    let runs = |p: &[calimero_client::receipt::StepRunProof]| -> Vec<String> {
        p.iter().map(|p| p.run.clone()).collect()
    };
    assert_eq!(runs(&source.inherited), ["j0-1-0:s0.0", "j0-9-0:s3.0"]);
    assert_eq!(runs(&source.runs), [format!("j0-9-1:t{}", c.ticks - 1)]);
    assert_eq!(source.job.resumed_from.as_deref(), Some(RESUMED));
}

#[test]
fn a_done_step_whose_output_was_pruned_is_not_inherited() {
    let mut w = half_done();
    let old_file = job_file_id("j0-1-0", &file_mark(5).id);
    let _gone = (w.r.machine.state.component.tables.job_files()).remove(&old_file);
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    let new = resumed(&w).expect("no resumed job");
    assert!(w.r.machine.job_steps(RESUMED, 0).is_empty(), "a reruns");
    assert_eq!((new.runs, new.kept_outputs), (1, 0));
}

#[test]
fn a_resume_inherits_at_most_its_bound_of_steps_and_outputs_in_start_order() {
    let mut w = submitted(None);
    let start = |s: &str| json!({ "start": { "step": s, "method": "step" } });
    let list = json!({ "v": 1, "commands": [start("a"), start("b"), start("c")] });
    end_tick(&mut w, T0, &list, vec![]);
    for (i, files) in [(0u16, vec![5, 6]), (1, vec![7]), (2, vec![8])] {
        let outs = files.into_iter().map(file_mark).collect();
        let _done = end_done(&mut w, &format!("j0-1-0:s0.{i}"), b"\"ok\"", outs);
    }
    let names = |w: &World, steps, outputs| -> Vec<String> {
        (w.r.machine
            .inheritable("j0-1-0", steps, outputs)
            .into_iter())
        .map(|(_, row)| row.step)
        .collect()
    };
    assert_eq!(names(&w, 2, 100), ["a", "b"], "by steps");
    assert_eq!(names(&w, 100, 3), ["a", "b"], "by outputs");
    assert_eq!(names(&w, 100, 2), ["a"], "stops at the first past it");
    assert_eq!(names(&w, 100, 100), ["a", "b", "c"]);
}

#[test]
fn a_resume_keeps_the_pins_of_the_job_it_resumes() {
    let mut w = world();
    submit_pinned(&mut w, PKG, vec![pin(0xaa)]);
    cancel(&mut w, person());
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    assert_eq!(w.r.machine.job_pins(RESUMED), [pin(0xaa)]);
    let new = resumed(&w).unwrap();
    let tick = w.record(&format!("{RESUMED}:t{}", new.ticks - 1));
    assert_eq!(tick.method, "drive");
    assert_eq!(tick.compute_bundle, Some("aa".repeat(32)));
    assert_eq!(new.pin_count, 1);
}

#[test]
fn a_resume_is_dropped_unless_its_submitter_or_the_owner_resumes_an_ended_job_with_its_files() {
    let released = || {
        let mut w = failed_job();
        release(&mut w, person());
        w
    };
    let finished = || {
        let mut w = submitted(None);
        finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
        w
    };
    let resumed_once = || {
        let mut w = failed_job();
        let other = resume_as("j0-8-0", "j0-1-0", None, false);
        call_with(&mut w, person(), None, vec![other]);
        assert!(w.r.machine.job("j0-8-0").is_some());
        w
    };
    // A delivery left pending holds the job out of release, so only the resume rules refuse it.
    let delivering = |list: Value, resume: bool| {
        let mut w = submitted(None);
        edit_job(&mut w, |j| j.delivery_count = 1);
        end_tick(&mut w, T0, &list, vec![]);
        if resume {
            call_with(
                &mut w,
                person(),
                None,
                vec![resume_as("j0-8-0", "j0-1-0", None, false)],
            );
            assert!(w.r.machine.job("j0-8-0").is_some());
        }
        assert!(w
            .r
            .machine
            .state
            .component
            .tables
            .job_releasing()
            .get("j0-1-0")
            .is_none());
        w
    };
    let finish = json!({ "v": 1, "commands": [{ "finish": {} }] });
    let fail = json!({ "v": 1, "commands": [{ "fail": { "reason": "boom" } }] });
    let root = || Caller::Account {
        account: "root".into(),
    };
    // A release that takes several sweeps has begun but left the job's files listed.
    let releasing = || {
        let mut w = failed_job();
        edit_job(&mut w, |j| j.released = true);
        let tables = &w.r.machine.state.component.tables;
        let _new = tables.job_releasing().insert("j0-1-0".into(), 0);
        w
    };
    // A delivery left pending keeps a released job out of `releasing`: only its mark refuses it.
    let released_delivering = || {
        let mut w = submitted(None);
        edit_job(&mut w, |j| j.delivery_count = 1);
        let list = json!({ "v": 1, "commands": [{ "fail": { "reason": "boom" } }] });
        end_tick(&mut w, T0, &list, vec![]);
        release(&mut w, person());
        let queue = w.r.machine.state.component.tables.job_releasing();
        assert!(job(&w).released && queue.get("j0-1-0").is_none());
        w
    };
    let cases: [(&str, Caller, Build); 14] = [
        (
            "released, delivering",
            person(),
            Box::new(released_delivering),
        ),
        ("releasing", person(), Box::new(releasing)),
        (
            "finished, delivering",
            person(),
            Box::new(move || delivering(finish.clone(), false)),
        ),
        (
            "resumed already, delivering",
            person(),
            Box::new(move || delivering(fail.clone(), true)),
        ),
        ("running", person(), Box::new(|| submitted(None))),
        ("the owner, not said to be", root(), Box::new(failed_job)),
        ("finished", person(), Box::new(finished)),
        ("released", person(), Box::new(released)),
        ("resumed already", person(), Box::new(resumed_once)),
        (
            "another account",
            Caller::Account {
                account: "bob".into(),
            },
            Box::new(failed_job),
        ),
        ("public", Caller::Public, Box::new(failed_job)),
        (
            "visitor",
            Caller::Visitor {
                link: "l".into(),
                key: "v".into(),
            },
            Box::new(failed_job),
        ),
        (
            "an app",
            Caller::App {
                app: "other".into(),
            },
            Box::new(failed_job),
        ),
        ("the system", Caller::System, Box::new(failed_job)),
    ];
    for (case, caller, world) in cases {
        let mut w = world();
        call_with(&mut w, caller, None, vec![resume_of("j0-1-0", None)]);
        assert!(resumed(&w).is_none(), "{case}");
    }
    let mut w = failed_job();
    let by_owner = resume_as(RESUMED, "j0-1-0", None, true);
    call_with(&mut w, root(), None, vec![by_owner]);
    assert_eq!(resumed(&w).expect("the owner's").principal, root());
}

#[test]
fn a_failed_job_resumes_on_day_thirty_and_its_files_go_ninety_days_after_it_ended() {
    let mut w = failed_job();
    let ended = job(&w).ended_ms;
    sweep_at(&mut w, ended + 30 * DAY_MS);
    assert!(!job_files(&w).is_empty(), "kept for a resume");
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    assert!(resumed(&w).is_some(), "day 30");

    let mut w = failed_job();
    sweep_at(&mut w, ended + JOB_KEEP_MS);
    assert!(job_files(&w).is_empty(), "aged out with its record");
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    assert!(resumed(&w).is_none(), "day 90");

    let mut w = submitted(None);
    finished_with(&mut w, &json!({ "v": 1, "commands": [{ "finish": {} }] }));
    assert!(
        w.r.machine
            .state
            .component
            .tables
            .job_releasing()
            .get("j0-1-0")
            .is_some(),
        "a finished job's files at once"
    );
}

#[test]
fn a_job_ninety_days_ended_is_not_resumed_before_a_sweep_releases_it() {
    let mut w = failed_job();
    let due = job(&w).ended_ms + JOB_KEEP_MS;
    w.r.machine.state.component.head.last_ts_ms = due;
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    assert!(resumed(&w).is_none());
}

#[test]
fn a_sweep_ends_at_most_its_release_step_of_kept_jobs() {
    let mut w = failed_job();
    let at = job(&w).ended_ms + JOB_KEEP_MS;
    let kept = job(&w);
    let tables = &w.r.machine.state.component.tables;
    for n in 0..JOB_RELEASE_STEP + 5 {
        let id = format!("j9-{n}-0");
        let _new = tables.jobs().insert(id.clone(), Job { id, ..kept.clone() });
    }
    sweep_at(&mut w, at);
    let tables = &w.r.machine.state.component.tables;
    let left = (tables.jobs().first_n("kept", &[], u32::MAX).into_iter())
        .filter(|(_, j)| j.kept_until_ms() != u64::MAX)
        .count();
    assert_eq!(left, 6);
}

#[test]
fn a_released_failed_job_is_never_resumed_and_its_receipt_still_reads() {
    let mut w = failed_job();
    let sealed = receipt_rows(&w);
    release(&mut w, person());
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    assert!(resumed(&w).is_none(), "released, not yet swept");
    let at = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    assert!(job_files(&w).is_empty());
    let mut root = failed_job();
    release(&mut root, person());
    let by_owner = resume_as(RESUMED, "j0-1-0", None, true);
    call_with(
        &mut root,
        Caller::Account {
            account: "root".into(),
        },
        None,
        vec![by_owner],
    );
    assert!(resumed(&root).is_none(), "not even by the owner");
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    assert!(resumed(&w).is_none(), "released and swept");
    assert_eq!(status(&w).unwrap().reason.as_deref(), Some("boom"));
    assert!(w.r.machine.job_receipt_source("j0-1-0", true).is_ok());
    assert_eq!(receipt_rows(&w), sealed);
}

#[test]
fn a_failed_jobs_files_hold_their_charge_while_kept_and_give_it_back_on_release() {
    let mut w = world();
    let charged = copy_bytes(&w.r.machine.state.component.blobs.records, &submission());
    assert!(charged > 0);
    let change = charging(submit_of("j0-1-0", submission()), charged);
    call_with(&mut w, person(), None, vec![change]);
    let list = json!({ "v": 1, "commands": [{ "fail": { "reason": "boom" } }] });
    end_tick(&mut w, T0, &list, vec![]);
    let files = job_files(&w);
    let at = job(&w).ended_ms + 30 * DAY_MS;
    sweep_at(&mut w, at);
    sweep_at(&mut w, at + BLOB_IDLE_MS + SWEEP_EVERY_MS);
    assert_eq!(refunded(&w, &files), 0, "held while kept");
    release(&mut w, person());
    let at = at + BLOB_IDLE_MS + 2 * SWEEP_EVERY_MS;
    sweep_at(&mut w, at);
    sweep_at(&mut w, at + BLOB_IDLE_MS + SWEEP_EVERY_MS);
    assert_eq!(refunded(&w, &files), charged, "given back on release");
}

#[test]
fn a_resume_is_dropped_once_the_app_runs_another_release() {
    let resume_under = |release: &str| {
        let mut w = failed_job();
        let mut change = resume_of("j0-1-0", None);
        if let JobChange::Resume { release: named, .. } = &mut change {
            release.clone_into(named);
        }
        call_with(&mut w, person(), None, vec![change]);
        resumed(&w)
    };
    assert!(resume_under("com.test.app@2.0.0").is_none());
    let same = resume_under(super::jobs::RELEASE).expect("the release it was submitted under");
    assert_eq!(same.release, super::jobs::RELEASE);
}

#[test]
fn a_call_that_resumes_starts_no_second_job_and_a_resume_needs_the_stated_budget() {
    let mut w = failed_job();
    let again = resume_as("j0-9-1", "j0-1-0", None, false);
    call_with(
        &mut w,
        person(),
        None,
        vec![resume_of("j0-1-0", None), again],
    );
    assert!(resumed(&w).is_some());
    assert!(w.r.machine.job("j0-9-1").is_none(), "one job per call");

    let mut w = failed_job();
    call_stating(
        &mut w,
        person(),
        None,
        None,
        vec![resume_of("j0-1-0", None)],
    );
    assert!(resumed(&w).is_none(), "no budget stated, no job");
}

#[test]
fn an_account_over_its_open_jobs_resumes_none() {
    let mut w = failed_job();
    for n in 0..calimero_app_host::MAX_OPEN_JOBS_PER_ACCOUNT {
        let id = format!("j0-{}-0", 20 + n);
        call_with(&mut w, person(), None, vec![submit_of(&id, submission())]);
    }
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    assert!(resumed(&w).is_none());
}

/// A world whose running release marks `onDelivered` as its job delivery method.
fn delivering(mut w: World) -> World {
    let a = w.push(&ComponentCmd::Upgrade {
        bundle: "b3".into(),
        compute_bundle: None,
        job_delivery: Some("onDelivered".into()),
        base_index: w.last,
        restore_point: None,
        ts_ms: 0,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    w
}

/// The final deliveries queued for `job`: the rows that carry an end.
fn finals(w: &World, job: &str) -> Vec<crate::component::jobs::Delivery> {
    let rows = w.r.machine.job_deliveries(job);
    rows.into_iter().filter(|d| d.end.is_some()).collect()
}

#[test]
fn every_ending_path_queues_exactly_one_final_delivery() {
    let attempt = |owner: &str| {
        let a = serde_json::from_value::<AttemptEntry>(json!({
            "run": T0, "attempt": 1, "node": 4, "jobKey": "ab".repeat(32),
            "assignmentDigest": "cd".repeat(32), "tsMs": 1, "owner": owner,
        }))
        .unwrap();
        ComponentCmd::ComputeAttempt(Box::new(a))
    };
    let transfer = |w: &World| {
        let ts = w.r.machine.state.component.head.last_ts_ms + 1;
        raw_entry(
            &json!({ "op": "componentJobsTransferred", "args": { "owner": "carol", "ts_ms": ts } }),
        )
    };
    type Ending<'a> = Box<dyn Fn(&mut World) + 'a>;
    let paths: Vec<(&str, Ending<'_>)> = vec![
        (
            "cancel",
            Box::new(|w| w.r.machine.cancel_running("j0-1-0", 7).unwrap()),
        ),
        (
            "transfer",
            Box::new(|w| {
                w.last += 1;
                let a = w.r.apply(w.last, &transfer(w));
                assert!(a.status == Status::Ok, "{a:?}");
            }),
        ),
        (
            "another owner's attempt",
            Box::new(move |w| {
                let _ = w.push(&attempt("carol"));
            }),
        ),
        (
            "no owner on the attempt",
            Box::new(move |w| {
                let _ = w.push(&attempt(""));
            }),
        ),
        (
            "expired",
            Box::new(|w| {
                let at = job(w).expires_ms;
                let a = w.push(&ComponentCmd::Sweep { ts_ms: at });
                assert!(a.status == Status::Ok, "{a:?}");
            }),
        ),
    ];
    for (name, end) in paths {
        let mut w = delivering(submitted(None));
        end(&mut w);
        assert_ne!(job(&w).state, JobState::Running, "{name} ended the job");
        assert_eq!(finals(&w, "j0-1-0").len(), 1, "{name}: one final");
        let mut j = job(&w);
        w.r.machine.queue_final(&mut j, 99);
        assert_eq!(finals(&w, "j0-1-0").len(), 1, "{name}: not queued again");
    }
}

#[test]
fn a_resumed_job_owes_its_own_final_delivery_counting_only_its_own_deliveries() {
    let mut w = half_done_in(delivering(submitted(None)));
    let old = finals(&w, "j0-1-0");
    assert_eq!(old.len(), 1, "the failed job's own final");
    call_with(&mut w, person(), None, vec![resume_of("j0-1-0", None)]);
    let new = resumed(&w).expect("no resumed job");
    assert_eq!(
        new.final_delivery,
        Some(crate::component::jobs::FinalDelivery::Owed)
    );
    assert_eq!((new.delivery_count, new.delivered), (0, 0));
    assert!(
        w.r.machine.job_deliveries(RESUMED).is_empty(),
        "inherited outputs are not delivered"
    );

    let mine = file_mark(6);
    let list = json!({ "v": 1, "commands": [
        { "deliver": { "file": mine.id, "name": "f" } }, { "finish": {} }] });
    end_tick(&mut w, "j0-9-0:t3", &list, vec![mine]);
    let from = |index| DeliveryFrom {
        job: RESUMED.into(),
        index,
    };
    assert!(
        finals(&w, RESUMED).is_empty(),
        "no final while its file is pending"
    );
    assert!(w.r.machine.end_delivery(&from(0), None, 9));
    let own = finals(&w, RESUMED);
    assert_eq!(own.len(), 1);
    let end = own[0].end.as_ref().unwrap();
    assert_eq!(
        (end.state, end.delivered, end.dropped),
        (JobState::Finished, 1, 0)
    );
    assert_eq!(
        finals(&w, "j0-1-0").len(),
        1,
        "the old job's final is untouched"
    );
}

#[test]
fn a_job_ends_at_the_ending_entrys_time_whichever_entry_ends_it() {
    let mut w = submitted(None);
    let list = json!({ "v": 1, "commands": [{ "finish": {} }] });
    let mut entry = tick_final(&mut w, T0, list.to_string().as_bytes(), vec![], None);
    entry.ts_ms = 5_000_000;
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(job(&w).state, JobState::Finished);
    assert_eq!(job(&w).ended_ms, 5_000_000);
    assert_eq!(w.r.machine.state.component.head.last_ts_ms, 5_000_000);
}

#[test]
fn an_ended_job_counts_toward_its_submitters_kept_cap_from_its_end_and_once() {
    let mut w = world();
    let ids: Vec<String> = (0..3).map(|i| format!("j0-1-{i}")).collect();
    for id in &ids {
        call_with(&mut w, person(), None, vec![submit_of(id, submission())]);
        w.r.machine.cancel_running(id, 5).unwrap();
    }
    assert_eq!(kept(&w), 3, "held for a resume, unslimmed, and counted");
    let id = &ids[0];
    call_with(
        &mut w,
        person(),
        None,
        vec![JobChange::Release { job: id.clone() }],
    );
    assert!(w.r.machine.job(id).unwrap().released);
    assert_eq!(kept(&w), 3, "a release counts nothing twice");
}

#[test]
fn a_submit_past_the_kept_cap_is_refused_and_one_below_it_is_not() {
    let cap = u32::try_from(calimero_app_host::MAX_KEPT_JOBS_PER_SUBMITTER).unwrap();
    let mut w = world();
    let account = person().account().unwrap().to_owned();
    let set = |w: &mut World, n: u32| {
        let rows = &mut w.r.machine.state.component.tables.kept_jobs();
        let _old = rows.insert(account.clone(), n);
    };
    set(&mut w, cap - 1);
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j0-1-0", submission())],
    );
    assert!(w.r.machine.job("j0-1-0").is_some(), "one below the cap");
    w.r.machine.cancel_running("j0-1-0", 5).unwrap();
    assert_eq!(kept(&w), cap);
    let id = "j0-9-9";
    call_with(&mut w, person(), None, vec![submit_of(id, submission())]);
    assert!(w.r.machine.job(id).is_none(), "at the cap");
    // The cap alone refused it: one job fewer kept and the same submit goes through.
    set(&mut w, cap - 1);
    call_with(&mut w, person(), None, vec![submit_of(id, submission())]);
    assert!(w.r.machine.job(id).is_some(), "below the cap again");
}

#[test]
fn dropping_a_job_that_was_never_counted_leaves_the_kept_count_at_zero() {
    let mut w = world();
    ada_ends_jobs(&mut w, 2);
    let account = person().account().unwrap().to_owned();
    let _old =
        w.r.machine
            .state
            .component
            .tables
            .kept_jobs()
            .remove(&account);
    for id in ["j0-1-0", "j0-2-0"] {
        let release = JobChange::Release { job: id.into() };
        call_with(&mut w, person(), None, vec![release]);
    }
    let start = w.r.machine.state.component.head.last_ts_ms + SWEEP_EVERY_MS;
    for k in 0..12 {
        sweep_at(&mut w, start + JOB_KEEP_MS + k * RELEASE_EVERY_MS);
    }
    assert_eq!(kept_of(&w, &person()), 0, "never wrapped");
    let rows = w.r.machine.state.component.tables.kept_jobs().under(&[]);
    assert!(rows.is_empty(), "no keptJobs row is left");
}

/// A resume judges each pin again, because a pin an earlier owner's rights allowed can be
/// refused once the app changed hands.
#[test]
fn a_pin_the_old_owner_alone_allowed_is_refused_after_a_transfer() {
    let (mut s, mut app) = packages("private", true);
    let rec = s.packages.records.get_mut("other").unwrap();
    rec.versions.get_mut("2.0.0").unwrap().orgs = ["o1".to_owned()].into();
    let _o1 = s.orgs.records.insert("o1".into(), org_of("o1", &["alice"]));
    let held = pin_for(&s, &app, Some("zed"), &Default::default(), "other", "2.0.0").unwrap();
    assert!(
        !held.refused && !held.by_org,
        "allowed by the owner: {held:?}"
    );
    app.owner = "carol".into();
    let now = pin_for(&s, &app, Some("zed"), &Default::default(), "other", "2.0.0").unwrap();
    assert!(now.refused, "carol may not pin it: {now:?}");
}

#[test]
fn the_host_is_given_the_pins_a_job_holds_but_not_a_refused_one() {
    let mut w = world();
    submit_pinned(&mut w, PKG, vec![pin(0xaa)]);
    let refused = JobPin {
        refused: true,
        ..other(0)
    };
    let key = ("j0-1-0".to_owned(), "other".to_owned(), "2.0.0".to_owned());
    let _new =
        w.r.machine
            .state
            .component
            .tables
            .job_pins()
            .insert(key, refused);
    let runs = w.r.machine.runs_provider(None);
    let pins = runs.job_pins("j0-1-0").unwrap();
    assert_eq!(pins, [("pkg".to_owned(), "1.0.0".to_owned())]);
    assert!(runs.job_pins("nope").unwrap().is_empty());
}
