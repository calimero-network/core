//! How a replica applies job changes: the submitter is the entry's caller, and every rule the
//! host core checked is judged again from the entry alone.

use super::runs::{job_key, World, INPUT};
use super::*;
use crate::component::budget::Units;
use crate::component::jobs::{job_file_id, JobChange, JobState, Submission};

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
        owner: "alice".into(),
        modules: Vec::new(),
    }
}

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
fn a_job_records_the_entrys_caller_as_its_submitter_and_its_budget() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j1", None)]);
    let key = Caller::ApiKey {
        key: "k".into(),
        account: "ada".into(),
    };
    call_with(&mut w, key.clone(), None, vec![submit("j2", Some(BUDGET))]);

    let j1 = w.r.machine.job("j1").unwrap();
    assert_eq!((j1.principal, j1.via), (person(), None));
    assert_eq!(j1.state, JobState::Running);
    let j2 = w.r.machine.job("j2").unwrap();
    assert_eq!(j2.principal, key);
    for j in ["j1", "j2"] {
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
    assert_eq!(open, ["j1", "j2"]);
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
    call_with(&mut w, person(), None, vec![submit("jlow", Some(lower))]);
    call_with(&mut w, person(), None, vec![submit("jhigh", Some(higher))]);
    call_with(&mut w, person(), None, vec![submit("jmix", Some(mixed))]);
    assert_eq!(max_of(&w, "jlow"), Some(lower));
    assert_eq!(max_of(&w, "jhigh"), Some(BUDGET));
    assert_eq!(
        max_of(&w, "jmix"),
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
            let job = format!("j{i}{j}");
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
    call_stating(&mut w, person(), None, Some(zero), vec![submit("jz", None)]);
    assert!(w.r.machine.job("jz").is_none());
    let tick = tick_with(&mut w, vec![submit("jtick", Some(BUDGET))]);
    assert!(!tick.conflict, "{tick:?}");
    assert!(w.r.machine.job("jtick").is_none());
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
    call_stating(&mut w, key, None, None, vec![submit("jkey", None)]);
    call_stating(&mut w, app, None, None, vec![submit("japp", None)]);
    call_stating(
        &mut w,
        Caller::System,
        None,
        None,
        vec![submit("jsys", None)],
    );
    call_stating(
        &mut w,
        person(),
        Some("other"),
        None,
        vec![submit("jvia", None)],
    );
    call_with(&mut w, person(), None, vec![submit("jzero", Some(zero))]);
    call_with(&mut w, person(), None, vec![submit("noj", None)]);
    for j in ["jkey", "japp", "jsys", "jvia", "jzero", "noj"] {
        assert!(w.r.machine.job(j).is_none(), "{j} was submitted");
    }
    assert!(w.r.machine.state.component.head.open_jobs.is_empty());
}

#[test]
fn a_known_job_id_is_not_submitted_again() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j1", Some(BUDGET))]);
    let other = Caller::Account {
        account: "bob".into(),
    };
    call_with(&mut w, other, None, vec![submit("j1", None)]);
    let j1 = w.r.machine.job("j1").unwrap();
    assert_eq!(j1.principal, person());
    assert_eq!(max_of(&w, "j1"), Some(BUDGET));
}

#[test]
fn a_call_submits_at_most_one_job_at_apply() {
    let mut w = world();
    call_with(
        &mut w,
        person(),
        None,
        vec![submit("ja", None), submit("jb", None)],
    );
    assert!(w.r.machine.job("ja").is_some());
    assert!(w.r.machine.job("jb").is_none());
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
            vec![submit(&format!("jp{i}"), None)],
        );
    }
    assert!(w.r.machine.job(&format!("jp{}", per - 1)).is_some());
    assert!(
        w.r.machine.job(&format!("jp{per}")).is_none(),
        "past the account's limit"
    );
    call_with(&mut w, account(0), None, vec![submit("jother", None)]);
    assert!(
        w.r.machine.job("jother").is_some(),
        "another account's limit is its own"
    );

    let mut w = world();
    let all = calimero_app_host::MAX_OPEN_JOBS;
    for n in 0..all {
        call_with(
            &mut w,
            account(n / per),
            None,
            vec![submit(&format!("j{n}"), None)],
        );
    }
    assert_eq!(w.r.machine.state.component.head.open_jobs.len(), all);
    call_with(&mut w, account(all), None, vec![submit("jlast", None)]);
    assert!(w.r.machine.job("jlast").is_none(), "past the app's bound");
}

#[test]
fn a_job_id_with_a_dot_a_slash_a_colon_or_past_its_length_is_not_submitted() {
    let mut w = world();
    let long = format!("j{}", "x".repeat(calimero_app_host::MAX_JOB_ID_BYTES));
    for id in ["j1.2", "j/x", "j1:s0", long.as_str()] {
        call_with(&mut w, person(), None, vec![submit(id, None)]);
        assert!(w.r.machine.job(id).is_none(), "{id}");
    }
}

#[test]
fn a_result_method_submits_no_job() {
    let mut w = world();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut done = w.done("r1", &k);
    done.result.job_changes = vec![submit("j1", Some(BUDGET))];
    let a = w.finish(done);
    assert!(!a.conflict, "{a:?}");
    assert!(w.r.machine.job("j1").is_none());
}

fn key_of(account: &str, key: &str) -> Caller {
    Caller::ApiKey {
        key: key.into(),
        account: account.into(),
    }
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
        call_with(&mut w, ada(i), None, vec![submit(&format!("ja{i}"), None)]);
    }
    call_with(
        &mut w,
        key_of("ada", "k3"),
        None,
        vec![submit("jover", None)],
    );
    assert!(w.r.machine.job("jover").is_none(), "a fifth for ada");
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
        let j = format!("j{i}");
        call_with(&mut w, caller.clone(), None, vec![submit(&j, None)]);
        assert!(w.r.machine.job(&j).is_none(), "{caller:?}");
    }
}

#[test]
fn a_budget_on_a_delivered_or_synchronous_xcall_entry_submits_no_job() {
    let mut w = world();
    for (j, delivered) in [("jd", true), ("js", false)] {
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
            .insert("jghost".into());
    call_with(&mut w, person(), None, vec![submit("j1", None)]);
    assert!(w.r.machine.job("j1").is_none());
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
    call_with(&mut w, person(), None, vec![submit("j1", None)]);
    let job = w.r.machine.job("j1").unwrap();
    assert_eq!(job.runner, "runner");
    let ids: Vec<&str> = std::iter::once(&job.yaml)
        .chain(&job.inputs)
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [job_file_id("j1", &fid(INPUT)), job_file_id("j1", &fid(2))]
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
    assert_ne!(job_file_id("j1", &fid(2)), job_file_id("j2", &fid(2)));
}

#[test]
fn a_submit_whose_files_break_a_rule_is_dropped_at_apply() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j0", None)]);
    let copy = job_file_id("j0", &fid(INPUT));
    let cases = [
        ("jyaml", fid(9), vec![fid(2)]),
        ("jinput", fid(INPUT), vec![fid(2), fid(9)]),
        ("jtwice", fid(INPUT), vec![fid(2), fid(2)]),
        ("jcopy", fid(INPUT), vec![copy.clone()]),
        ("jcopyyaml", copy, vec![]),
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
    assert_eq!(open, ["j0"]);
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
        vec![submit_of("jok", with(fid(INPUT), vec![fid(2)]))],
    );
    assert!(w.r.machine.job("jok").is_some());
    let raw = FileMark::fixture_id(2);
    let blobs = std::sync::Arc::make_mut(&mut w.r.machine.state.component.blobs.records);
    blobs.get_mut(&raw).unwrap().file.scope = Some("run-1".into());
    for (j, yaml, inputs) in [
        ("jyaml", fid(2), vec![]),
        ("jinput", fid(INPUT), vec![fid(2)]),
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
    for (j, runner) in [("j1", ""), ("j2", "pkg@abc:runner"), ("j3", long.as_str())] {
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
    call_with(&mut w, person(), None, vec![submit("j1", None)]);
    let runs = w.r.machine.runs_provider(None);
    let status = runs.job("j1").unwrap().unwrap();
    assert_eq!(status.state, calimero_app_host::JobState::Running);
    assert_eq!(
        (status.used.fuel, status.used.wall_ms, status.delivered),
        (0, 0, 0)
    );
    assert!(runs.job("j2").unwrap().is_none());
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
    for (j, inputs) in [("jover", &ids[..]), ("jat", &ids[..limit])] {
        let s = Submission {
            inputs: inputs.to_vec(),
            ..submission()
        };
        call_with(&mut w, person(), None, vec![submit_of(j, s)]);
    }
    assert!(w.r.machine.job("jover").is_none());
    assert_eq!(w.r.machine.job("jat").unwrap().inputs.len(), limit);
}

#[test]
fn an_unreadable_job_record_makes_the_status_read_fail_closed() {
    let mut w = world();
    call_with(&mut w, person(), None, vec![submit("j1", None)]);
    let state = w.r.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let key = tables::record_key("jobs", &[KeyPart::Str("j1".into())]);
    tx.put_hidden(rows::TABLES, &key, b"not cbor");
    tx.commit().unwrap();
    assert!(w.r.machine.runs_provider(None).job("j1").is_err());
}

#[test]
fn a_file_named_as_the_yaml_and_an_input_is_one_copy_pinned_once() {
    let mut w = world();
    let s = Submission {
        inputs: vec![fid(INPUT), fid(2)],
        ..submission()
    };
    call_with(&mut w, person(), None, vec![submit_of("j1", s)]);
    let job = w.r.machine.job("j1").unwrap();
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
        submission, owner, ..
    } = submit("j1", None);
    let mut lacking = methods();
    let _runner = lacking.remove("runner");
    let too_many = (0..=calimero_app_host::MAX_JOB_METHODS)
        .map(|n| (format!("m{n}"), RUNNER_CAPS))
        .chain(methods())
        .collect();
    for (j, methods) in [("jl", lacking), ("jm", too_many)] {
        let change = JobChange::Submit {
            job: j.into(),
            submission: submission.clone(),
            methods,
            owner: owner.clone(),
            modules: Vec::new(),
        };
        call_with(&mut w, person(), None, vec![change]);
        assert!(w.r.machine.job(j).is_none(), "{j}");
    }
}
