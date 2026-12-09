//! How a replica applies job changes: the submitter is the entry's caller, and every rule the
//! host core checked is judged again from the entry alone.

use super::runs::{job_key, World, INPUT};
use super::*;
use crate::component::budget::Units;
use crate::component::jobs::{copy_bytes, job_file_id, JobChange, JobState, Submission};

pub(super) const BUDGET: Units = Units {
    fuel: 1_000,
    wall_ms: 60_000,
};

pub(super) fn person() -> Caller {
    Caller::Account {
        account: "ada".into(),
    }
}

fn submit(job: &str, max_usage: Option<Units>) -> JobChange {
    submit_of(
        job,
        Submission {
            max_usage,
            ..submission()
        },
    )
}

pub(super) fn submit_of(job: &str, submission: Submission) -> JobChange {
    JobChange::Submit {
        job: job.into(),
        submission,
        methods: methods(),
        release: RELEASE.into(),
        owner: "bob".into(),
        modules: Vec::new(),
        charged: 0,
    }
}

/// `change`, a submit, as charged `bytes` by its leader.
pub(super) fn charging(mut change: JobChange, bytes: u64) -> JobChange {
    if let JobChange::Submit { charged, .. } = &mut change {
        *charged = bytes;
    }
    change
}

/// The release the leader names for the jobs a test submits.
pub(super) const RELEASE: &str = "com.test.app@1.0.0";

/// The caps of the compute methods the leader read off the pinned component.
pub(super) const RUNNER_CAPS: RunCaps = RunCaps {
    fuel: 100,
    memory_mib: 64,
    wall_secs: 10,
};

pub(super) fn methods() -> BTreeMap<String, RunCaps> {
    [("runner", RUNNER_CAPS), ("step", RUNNER_CAPS)]
        .into_iter()
        .map(|(m, c)| (m.to_owned(), c))
        .collect()
}

/// A runner over the app's upload [`INPUT`], with file `2` as its one input.
pub(super) fn submission() -> Submission {
    Submission {
        runner: "runner".into(),
        yaml: fid(INPUT),
        inputs: vec![fid(2)],
        max_usage: None,
    }
}

/// A world whose app holds files [`INPUT`] and `2`.
pub(super) fn world() -> World {
    let mut w = World::new();
    w.last += 1;
    let a = w.r.apply(w.last, &file_by(2, 0, None, Some("a")));
    assert!(a.status == Status::Ok, "{a:?}");
    w
}

/// A call by `caller`, through `via` when set, whose outcome carries `changes`; the caller stated
/// [`BUDGET`].
pub(super) fn call_with(w: &mut World, caller: Caller, via: Option<&str>, changes: Vec<JobChange>) {
    call_stating(w, caller, via, Some(BUDGET), changes);
}

/// As [`call_with`], with the budget the caller stated recorded as `max_usage`.
fn call_stating(
    w: &mut World,
    caller: Caller,
    via: Option<&str>,
    max_usage: Option<Units>,
    changes: Vec<JobChange>,
) {
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.caller = caller;
    c.via = via.map(str::to_owned);
    c.max_usage = max_usage;
    // The entry draws its ids where the job id it submits says, as the host's would.
    if let Some(JobChange::Submit { job, .. }) = changes.first() {
        (c.id_term, c.id_seq) = drawn_at(job).unwrap_or((c.id_term, c.id_seq));
    }
    c.outcome.job_changes = changes;
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
}

/// The (term, seq) a job id `j<term>-<seq>-<n>` was drawn at.
fn drawn_at(job: &str) -> Option<(u64, u64)> {
    let mut parts = job.strip_prefix('j')?.split('-').map(str::parse);
    Some((parts.next()?.ok()?, parts.next()?.ok()?))
}

/// A person's call that drew its ids at `drawn` and whose outcome carries `changes`.
fn call_drawing(w: &mut World, drawn: (u64, u64), changes: Vec<JobChange>) {
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.caller = person();
    c.max_usage = Some(BUDGET);
    (c.id_term, c.id_seq) = drawn;
    c.outcome.job_changes = changes;
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
}

/// A timer tick whose outcome carries `changes`: no caller stated a budget for it.
fn tick_with(w: &mut World, changes: Vec<JobChange>) -> Applied {
    let slot = 1_000 * (w.last + 1);
    let ComponentCmd::Tick(mut t) =
        crate::component::decode_entry(&super::tick(w.last, slot, Status::Ok, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    t.outcome.job_changes = changes;
    w.push(&ComponentCmd::Tick(t))
}

/// The most job `j`'s runs may use, if it was submitted.
fn max_of(w: &World, j: &str) -> Option<Units> {
    w.r.machine.job(j).map(|j| j.budget.max)
}

#[test]
fn a_job_records_the_release_its_submit_names() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j0-1-0", None)]);
    assert_eq!(w.r.machine.job("j0-1-0").unwrap().release, RELEASE);
}

#[test]
fn a_job_records_the_entrys_caller_as_its_submitter_and_its_budget() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j0-1-0", None)]);
    let key = Caller::ApiKey {
        key: "k".into(),
        account: "ada".into(),
    };
    call_with(
        &mut w,
        key.clone(),
        None,
        vec![submit("j0-2-0", Some(BUDGET))],
    );

    let j1 = w.r.machine.job("j0-1-0").unwrap();
    assert_eq!((j1.principal, j1.via), (person(), None));
    assert_eq!(j1.state, JobState::Running);
    let j2 = w.r.machine.job("j0-2-0").unwrap();
    assert_eq!(j2.principal, key);
    for j in ["j0-1-0", "j0-2-0"] {
        assert_eq!(max_of(&w, j), Some(BUDGET), "{j}");
    }
    let open: Vec<&str> =
        w.r.machine
            .state
            .component
            .head
            .open_jobs
            .iter()
            .map(String::as_str)
            .collect();
    assert_eq!(open, ["j0-1-0", "j0-2-0"]);
}

#[test]
fn a_submission_only_lowers_the_budget_the_caller_stated() {
    let mut w = world();
    let lower = Units {
        fuel: 10,
        wall_ms: 5_000,
    };
    let higher = Units {
        fuel: u64::MAX,
        wall_ms: u64::MAX,
    };
    let mixed = Units {
        fuel: 10,
        wall_ms: u64::MAX,
    };
    call_with(&mut w, person(), None, vec![submit("j0-11-0", Some(lower))]);
    call_with(
        &mut w,
        person(),
        None,
        vec![submit("j0-12-0", Some(higher))],
    );
    call_with(&mut w, person(), None, vec![submit("j0-13-0", Some(mixed))]);
    assert_eq!(max_of(&w, "j0-11-0"), Some(lower));
    assert_eq!(max_of(&w, "j0-12-0"), Some(BUDGET));
    assert_eq!(
        max_of(&w, "j0-13-0"),
        Some(Units {
            fuel: 10,
            wall_ms: BUDGET.wall_ms
        })
    );
}

#[test]
fn no_job_is_submitted_without_a_budget_its_caller_stated() {
    let mut w = world();
    let key = Caller::ApiKey {
        key: "k".into(),
        account: "ada".into(),
    };
    let visitor = Caller::Visitor {
        link: "l".into(),
        key: "v".into(),
    };
    for (i, caller) in [person(), key, visitor.clone()].into_iter().enumerate() {
        for (j, asked) in [None, Some(BUDGET)].into_iter().enumerate() {
            let job = format!("j0-{}-0", 30 + 2 * i + j);
            call_stating(
                &mut w,
                caller.clone(),
                None,
                None,
                vec![submit(&job, asked)],
            );
            assert!(w.r.machine.job(&job).is_none(), "{caller:?} {asked:?}");
        }
    }
    let zero = Units { fuel: 0, ..BUDGET };
    call_stating(
        &mut w,
        person(),
        None,
        Some(zero),
        vec![submit("j0-14-0", None)],
    );
    assert!(w.r.machine.job("j0-14-0").is_none());
    let tick = tick_with(&mut w, vec![submit("j0-15-0", Some(BUDGET))]);
    assert!(!tick.conflict, "{tick:?}");
    assert!(w.r.machine.job("j0-15-0").is_none());
}

#[test]
fn a_calls_xcalls_do_not_carry_the_budget_its_caller_stated() {
    let mut w = world();
    let send = || crate::component::xcall::XcallOut {
        app: "b".into(),
        method: "m".into(),
        args: Value::Null,
        on_behalf_of: None,
        budget: None,
        refs: Vec::new(),
    };
    for max_usage in [Some(BUDGET), None] {
        let ComponentCmd::Call(mut c) =
            crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
        else {
            unreachable!()
        };
        c.max_usage = max_usage;
        c.outcome.xcalls = vec![send()];
        let a = w.push(&ComponentCmd::Call(c));
        assert!(!a.conflict, "{a:?}");
    }
    for seq in 0..2 {
        let row = serde_json::to_value(w.r.machine.outgoing(seq).unwrap()).unwrap();
        assert!(row.get("maxUsage").is_none(), "{row}");
    }
}

#[test]
fn a_submit_that_breaks_a_rule_is_dropped_at_apply() {
    let mut w = world();
    let key = Caller::ApiKey {
        key: "k".into(),
        account: "ada".into(),
    };
    let app = Caller::App { app: "a".into() };
    let zero = Units { fuel: 0, ..BUDGET };
    call_stating(&mut w, key, None, None, vec![submit("j7-1-0", None)]);
    call_stating(&mut w, app, None, None, vec![submit("j7-2-0", None)]);
    call_stating(
        &mut w,
        Caller::System,
        None,
        None,
        vec![submit("j7-3-0", None)],
    );
    call_stating(
        &mut w,
        person(),
        Some("other"),
        None,
        vec![submit("j7-4-0", None)],
    );
    call_with(&mut w, person(), None, vec![submit("j7-5-0", Some(zero))]);
    call_with(&mut w, person(), None, vec![submit("noj", None)]);
    for j in ["j7-1-0", "j7-2-0", "j7-3-0", "j7-4-0", "j7-5-0", "noj"] {
        assert!(w.r.machine.job(j).is_none(), "{j} was submitted");
    }
    assert!(w.r.machine.state.component.head.open_jobs.is_empty());
}

#[test]
fn a_known_job_id_is_not_submitted_again() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j0-1-0", Some(BUDGET))]);
    let other = Caller::Account {
        account: "bob".into(),
    };
    call_with(&mut w, other, None, vec![submit("j0-1-0", None)]);
    let j1 = w.r.machine.job("j0-1-0").unwrap();
    assert_eq!(j1.principal, person());
    assert_eq!(max_of(&w, "j0-1-0"), Some(BUDGET));
}

#[test]
fn a_call_submits_at_most_one_job_at_apply() {
    let mut w = world();
    call_with(
        &mut w,
        person(),
        None,
        vec![submit("j0-21-0", None), submit("j0-21-1", None)],
    );
    assert!(w.r.machine.job("j0-21-0").is_some());
    assert!(w.r.machine.job("j0-21-1").is_none());
}

fn account(n: usize) -> Caller {
    Caller::Account {
        account: format!("a{n}"),
    }
}

#[test]
fn an_account_opens_at_most_its_own_limit_at_apply_and_the_app_at_most_its_bound() {
    let mut w = world();
    let per = calimero_app_host::MAX_OPEN_JOBS_PER_ACCOUNT;
    for i in 0..=per {
        call_with(
            &mut w,
            person(),
            None,
            vec![submit(&format!("j2-{i}-0"), None)],
        );
    }
    assert!(w.r.machine.job(&format!("j2-{}-0", per - 1)).is_some());
    assert!(
        w.r.machine.job(&format!("j2-{per}-0")).is_none(),
        "past the account's limit"
    );
    call_with(&mut w, account(0), None, vec![submit("j7-6-0", None)]);
    assert!(
        w.r.machine.job("j7-6-0").is_some(),
        "another account's limit is its own"
    );

    let mut w = world();
    let all = calimero_app_host::MAX_OPEN_JOBS;
    for n in 0..all {
        call_with(
            &mut w,
            account(n / per),
            None,
            vec![submit(&format!("j1-{n}-0"), None)],
        );
    }
    assert_eq!(w.r.machine.state.component.head.open_jobs.len(), all);
    call_with(&mut w, account(all), None, vec![submit("j9-0-0", None)]);
    assert!(w.r.machine.job("j9-0-0").is_none(), "past the app's bound");
}

#[test]
fn a_job_id_with_a_dot_a_slash_a_colon_or_past_its_length_is_not_submitted() {
    let mut w = world();
    let long = format!("j{}", "x".repeat(calimero_app_host::MAX_JOB_ID_BYTES));
    for id in ["j1.2", "j/x", "j0-1-0:s0", long.as_str()] {
        call_with(&mut w, person(), None, vec![submit(id, None)]);
        assert!(w.r.machine.job(id).is_none(), "{id}");
    }
}

#[test]
fn a_job_id_not_drawn_at_its_entrys_own_position_is_not_submitted() {
    let mut w = world();
    // The entry drew its ids at (3, 9): only `j3-9-<n>` is one of its own.
    for id in ["j3-8-0", "j2-9-0", "j3-9-x", "j3-9-01", "j3-9", "j1"] {
        call_drawing(&mut w, (3, 9), vec![submit(id, None)]);
        assert!(w.r.machine.job(id).is_none(), "{id}");
    }
    call_drawing(&mut w, (3, 9), vec![submit("j3-9-2", None)]);
    assert!(w.r.machine.job("j3-9-2").is_some());
}

#[test]
fn a_result_method_submits_no_job() {
    let mut w = world();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut done = w.done("r1", &k);
    done.result.job_changes = vec![submit("j0-1-0", Some(BUDGET))];
    let a = w.finish(done);
    assert!(!a.conflict, "{a:?}");
    assert!(w.r.machine.job("j0-1-0").is_none());
}

fn key_of(account: &str, key: &str) -> Caller {
    Caller::ApiKey {
        key: key.into(),
        account: account.into(),
    }
}

#[test]
fn a_submit_is_dropped_once_its_submitter_keeps_their_bound_of_ended_jobs() {
    let mut w = world();
    let cap = calimero_app_host::MAX_KEPT_JOBS_PER_SUBMITTER as u32;
    let account = person().account().unwrap().to_owned();
    let _new = (w.r.machine.state.component.tables.kept_jobs()).insert(account.clone(), cap - 1);
    call_with(&mut w, person(), None, vec![submit("j1-1-0", None)]);
    assert!(w.r.machine.job("j1-1-0").is_some(), "one below the bound");
    let _new = (w.r.machine.state.component.tables.kept_jobs()).insert(account, cap);
    call_with(&mut w, person(), None, vec![submit("j2-2-0", None)]);
    assert!(w.r.machine.job("j2-2-0").is_none(), "at the bound");
}

#[test]
fn an_accounts_keys_share_its_open_job_limit() {
    let mut w = world();
    let per = calimero_app_host::MAX_OPEN_JOBS_PER_ACCOUNT;
    let ada = |i: usize| match i % 3 {
        0 => person(),
        1 => key_of("ada", "k1"),
        _ => key_of("ada", "k2"),
    };
    for i in 0..per {
        call_with(
            &mut w,
            ada(i),
            None,
            vec![submit(&format!("j3-{i}-0"), None)],
        );
    }
    call_with(
        &mut w,
        key_of("ada", "k3"),
        None,
        vec![submit("j7-7-0", None)],
    );
    assert!(w.r.machine.job("j7-7-0").is_none(), "a fifth for ada");
    let seen =
        w.r.machine
            .runs_provider(None)
            .open_jobs(&calimero_app_host::Caller::ApiKey {
                key_id: "k9".into(),
                account: "ada".into(),
            })
            .unwrap();
    assert_eq!(seen.by_account, per, "the host counts ada's keys as ada");
}

#[test]
fn a_caller_with_no_account_submits_no_job_at_apply() {
    let mut w = world();
    let visitor = Caller::Visitor {
        link: "l".into(),
        key: "v".into(),
    };
    let app = Caller::App { app: "a".into() };
    for (i, caller) in [visitor, Caller::Public, app].into_iter().enumerate() {
        let j = format!("j0-{}-0", 50 + i);
        call_with(&mut w, caller.clone(), None, vec![submit(&j, None)]);
        assert!(w.r.machine.job(&j).is_none(), "{caller:?}");
    }
}

#[test]
fn a_budget_on_a_delivered_or_synchronous_xcall_entry_submits_no_job() {
    let mut w = world();
    for (j, delivered) in [("j7-8-0", true), ("j7-9-0", false)] {
        let ComponentCmd::Call(mut c) =
            crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
        else {
            unreachable!()
        };
        c.caller = person();
        c.max_usage = Some(BUDGET);
        if delivered {
            c.xcall = Some(crate::component::xcall::XcallFrom {
                source: "other".into(),
                seq: 1,
                budget: None,
            });
        } else {
            c.via = Some("other".into());
        }
        c.outcome.job_changes = vec![submit(j, None)];
        let a = w.push(&ComponentCmd::Call(c));
        assert!(!a.conflict, "{a:?}");
        assert!(w.r.machine.job(j).is_none(), "{j}");
    }
}

#[test]
fn an_open_job_whose_record_is_missing_refuses_a_submit_at_apply() {
    let mut w = world();
    let _new =
        w.r.machine
            .state
            .component
            .head
            .open_jobs
            .insert("j7-10-0".into());
    call_with(&mut w, person(), None, vec![submit("j0-1-0", None)]);
    assert!(w.r.machine.job("j0-1-0").is_none());
}

/// Whether the app's record of file `id` is held, and how many references it has.
pub(super) fn seal_of(w: &World, id: &str) -> (bool, u64) {
    let raw = crate::component::parse_hex32(id).unwrap();
    let record = &w.r.machine.state.component.blobs.records[&raw];
    (record.file.held, record.refs)
}

#[test]
fn a_job_keeps_held_copies_of_its_files_under_its_own_keys_and_the_apps_stay_the_apps() {
    let mut w = world();
    let before = [seal_of(&w, &fid(INPUT)), seal_of(&w, &fid(2))];
    call_with(&mut w, person(), None, vec![submit("j0-1-0", None)]);
    let job = w.r.machine.job("j0-1-0").unwrap();
    assert_eq!(job.runner, "runner");
    let ids: Vec<&str> = std::iter::once(&job.yaml)
        .chain(&job.inputs)
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            job_file_id("j0-1-0", &fid(INPUT)),
            job_file_id("j0-1-0", &fid(2))
        ]
    );
    // Each copy is pinned by the job; tick 0, which reads the yaml, pins its copy once more.
    assert_eq!(seal_of(&w, ids[0]), (true, 2), "the yaml");
    assert_eq!(seal_of(&w, ids[1]), (true, 1), "the input");
    let file = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(2)];
    assert_eq!(job.inputs[0].size, file.size);
    assert_eq!(job.inputs[0].sha256, hex::encode(&file.file.sha256.0));
    assert_eq!(
        [seal_of(&w, &fid(INPUT)), seal_of(&w, &fid(2))],
        before,
        "the app's files are untouched"
    );
    assert_ne!(
        job_file_id("j0-1-0", &fid(2)),
        job_file_id("j0-2-0", &fid(2))
    );
}

#[test]
fn a_submit_whose_files_break_a_rule_is_dropped_at_apply() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j0-0-0", None)]);
    let copy = job_file_id("j0-0-0", &fid(INPUT));
    let cases = [
        ("j7-11-0", fid(9), vec![fid(2)]),
        ("j7-12-0", fid(INPUT), vec![fid(2), fid(9)]),
        ("j7-13-0", fid(INPUT), vec![fid(2), fid(2)]),
        ("j7-14-0", fid(INPUT), vec![copy.clone()]),
        ("j7-15-0", copy, vec![]),
    ];
    for (j, yaml, inputs) in cases {
        let s = Submission {
            yaml,
            inputs,
            ..submission()
        };
        call_with(&mut w, person(), None, vec![submit_of(j, s)]);
        assert!(w.r.machine.job(j).is_none(), "{j}");
    }
    let open: Vec<&String> = w.r.machine.state.component.head.open_jobs.iter().collect();
    assert_eq!(open, ["j0-0-0"]);
}

#[test]
fn a_file_that_goes_with_a_pipeline_runs_scope_is_neither_a_jobs_yaml_nor_an_input_at_apply() {
    let mut w = world();
    let with = |yaml, inputs| Submission {
        yaml,
        inputs,
        ..submission()
    };
    call_with(
        &mut w,
        person(),
        None,
        vec![submit_of("j7-16-0", with(fid(INPUT), vec![fid(2)]))],
    );
    assert!(w.r.machine.job("j7-16-0").is_some());
    let raw = FileMark::fixture_id(2);
    let blobs = std::sync::Arc::make_mut(&mut w.r.machine.state.component.blobs.records);
    blobs.get_mut(&raw).unwrap().file.scope = Some("run-1".into());
    for (j, yaml, inputs) in [
        ("j7-11-0", fid(2), vec![]),
        ("j7-12-0", fid(INPUT), vec![fid(2)]),
    ] {
        call_with(
            &mut w,
            person(),
            None,
            vec![submit_of(j, with(yaml, inputs))],
        );
        assert!(w.r.machine.job(j).is_none(), "{j}");
    }
}

#[test]
fn a_runner_that_names_no_method_of_the_app_is_dropped_at_apply() {
    let mut w = world();
    let long = "r".repeat(calimero_app_host::MAX_MODULE_REF_BYTES + 1);
    for (j, runner) in [
        ("j0-1-0", ""),
        ("j0-2-0", "pkg@abc:runner"),
        ("j0-3-0", long.as_str()),
    ] {
        let s = Submission {
            runner: runner.into(),
            ..submission()
        };
        call_with(&mut w, person(), None, vec![submit_of(j, s)]);
        assert!(w.r.machine.job(j).is_none(), "{runner}");
    }
}

#[test]
fn the_host_reads_a_jobs_status_from_its_record() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j0-1-0", None)]);
    let runs = w.r.machine.runs_provider(None);
    let status = runs.job("j0-1-0").unwrap().unwrap();
    assert_eq!(status.state, calimero_app_host::JobState::Running);
    assert_eq!(
        (status.used.fuel, status.used.wall_ms, status.delivered),
        (0, 0, 0)
    );
    assert!(runs.job("j0-2-0").unwrap().is_none());
}

/// Uploads `n` distinct files of one segment each and answers their ids.
fn upload_many(w: &mut World, n: u16) -> Vec<String> {
    (0..n)
        .map(|i| {
            let segment = calimero_identity::sha256(&i.to_le_bytes());
            let mark = FileMark {
                id: hex::encode(crate::files::file_id(&[segment])),
                segments: vec![hex::encode(segment)],
                ..FileMark::fixture(0, 5)
            };
            let id = mark.id.clone();
            w.last += 1;
            let cmd = crate::component::encode_entry(&ComponentCmd::File {
                mark,
                ts_ms: 0,
                key: None,
                uploader: Some("a".into()),
            });
            let a = w.r.apply(w.last, &cmd);
            assert!(a.status == Status::Ok, "{a:?}");
            id
        })
        .collect()
}

#[test]
fn a_submit_past_its_input_limit_is_dropped_at_apply() {
    let mut w = world();
    let limit = calimero_app_host::MAX_JOB_INPUTS;
    let ids = upload_many(&mut w, u16::try_from(limit + 1).unwrap());
    for (j, inputs) in [("j7-7-0", &ids[..]), ("j7-17-0", &ids[..limit])] {
        let s = Submission {
            inputs: inputs.to_vec(),
            ..submission()
        };
        call_with(&mut w, person(), None, vec![submit_of(j, s)]);
    }
    assert!(w.r.machine.job("j7-7-0").is_none());
    assert_eq!(w.r.machine.job("j7-17-0").unwrap().inputs.len(), limit);
}

#[test]
fn an_unreadable_job_record_makes_the_status_read_fail_closed() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j0-1-0", None)]);
    let state = w.r.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let key = tables::record_key("jobs", &[KeyPart::Str("j0-1-0".into())]);
    tx.put_hidden(rows::TABLES, &key, b"not cbor");
    tx.commit().unwrap();
    assert!(w.r.machine.runs_provider(None).job("j0-1-0").is_err());
}

#[test]
fn a_file_named_as_the_yaml_and_an_input_is_one_copy_pinned_once() {
    let mut w = world();
    let s = Submission {
        inputs: vec![fid(INPUT), fid(2)],
        ..submission()
    };
    call_with(&mut w, person(), None, vec![submit_of("j0-1-0", s)]);
    let job = w.r.machine.job("j0-1-0").unwrap();
    assert_eq!(job.yaml.id, job.inputs[0].id);
    assert_eq!(
        seal_of(&w, &job.yaml.id),
        (true, 2),
        "once by the job, once by tick 0"
    );
}

#[test]
fn a_submit_whose_pinned_methods_lack_its_runner_or_pass_their_limit_is_dropped_at_apply() {
    let mut w = world();
    let JobChange::Submit {
        submission,
        release,
        ..
    } = submit("j0-1-0", None)
    else {
        unreachable!()
    };
    let mut lacking = methods();
    let _runner = lacking.remove("runner");
    let too_many = (0..=calimero_app_host::MAX_JOB_METHODS)
        .map(|n| (format!("m{n}"), RUNNER_CAPS))
        .chain(methods())
        .collect();
    for (j, methods) in [("j7-18-0", lacking), ("j7-19-0", too_many)] {
        let change = JobChange::Submit {
            job: j.into(),
            submission: submission.clone(),
            methods,
            release: release.clone(),
            owner: String::new(),
            modules: Vec::new(),
            charged: 0,
        };
        call_with(&mut w, person(), None, vec![change]);
        assert!(w.r.machine.job(j).is_none(), "{j}");
    }
}

/// What the collect queue gives back for job `job`'s submit.
fn drop_refund(w: &World, job: &str) -> Option<u64> {
    let queued = &w.r.machine.state.component.head.collect_files;
    queued.get(&format!("job-drop:{job}")).copied()
}

#[test]
fn a_submits_charge_is_clamped_at_apply_to_its_copies_bytes() {
    let mut w = world();
    let charged = copy_bytes(&w.r.machine.state.component.blobs.records, &submission());
    let unknown = Submission {
        runner: "nope".into(),
        ..submission()
    };
    call_with(
        &mut w,
        person(),
        None,
        vec![charging(submit_of("j0-1-0", unknown), charged + 5)],
    );
    assert!(w.r.machine.job("j0-1-0").is_none());
    assert_eq!(
        drop_refund(&w, "j0-1-0"),
        Some(charged),
        "a dropped submit gives back its copies' bytes, no more"
    );
    let over = charging(submit_of("j0-2-0", submission()), charged + 5);
    call_with(&mut w, person(), None, vec![over]);
    assert!(w.r.machine.job("j0-2-0").is_some());
    assert_eq!(
        drop_refund(&w, "j0-2-0"),
        None,
        "the extra 5 is the leader's word"
    );
    let exact = charging(submit_of("j0-3-0", submission()), charged);
    call_with(&mut w, person(), None, vec![exact]);
    assert_eq!(drop_refund(&w, "j0-3-0"), None);
}

#[test]
fn a_submit_charges_each_file_once_though_the_app_holds_it() {
    let w = world();
    let records = &w.r.machine.state.component.blobs.records;
    let size = |n: u8| records[&FileMark::fixture_id(n)].size;
    let both = size(INPUT) + size(2);
    assert_eq!(copy_bytes(records, &submission()), both);
    let twice = Submission {
        inputs: vec![fid(INPUT), fid(2)],
        ..submission()
    };
    assert_eq!(
        copy_bytes(records, &twice),
        both,
        "the yaml named as an input too"
    );
}
