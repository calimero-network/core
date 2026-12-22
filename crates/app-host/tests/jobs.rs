//! The host core's policy for submitting jobs and reading their status.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use calimero_app_host::{
    Abi, ActiveRun, Caller, ComputeCaps, Directory, HostCore, Invocation, InvocationKind,
    JobChange, JobModule, JobState, JobStatus, MemoryFiles, OpenJobs, OrgRole, Runs, Status,
    Submission, TimerCtx, Units, Usage, BAD_MAX_USAGE, BAD_RUNNER, FUEL_STATE_ACCESS,
    INPUTS_RELEASED, JOB_ENDED, JOB_FILE_MISSING, JOB_FILE_SCOPED, JOB_INPUT_TWICE,
    JOB_NOT_RESUMABLE, JOB_RUNNING, JOB_SUBMITTER_UNKNOWN, MAX_JOB_ENDINGS_PER_CALL,
    MAX_JOB_ID_BYTES, MAX_JOB_INPUTS, MAX_JOB_METHODS, MAX_KEPT_JOBS_PER_SUBMITTER,
    MAX_MODULE_REF_BYTES, MAX_OPEN_JOBS, MAX_OPEN_JOBS_PER_ACCOUNT, MAX_RECEIPT_BYTES,
    MAX_USAGE_REQUIRED, MODULE_NOT_ALLOWED, MODULE_UNAVAILABLE, NOT_A_COMPUTE_METHOD,
    NOT_IN_RESULT_METHOD, NOT_THE_SUBMITTER, NO_COMPUTE_COMPONENT, NO_SUCH_JOB, ONE_JOB_PER_CALL,
    REASON_VIEW_ONLY, RECEIPT_TOO_LARGE, RECEIPT_VIEW_ONLY, RELEASE_CHANGED,
    TOO_MANY_COMPUTE_METHODS, TOO_MANY_JOBS, TOO_MANY_JOB_ENDINGS, TOO_MANY_JOB_INPUTS,
};
use serde_json::json;

struct NoDirectory;

impl Directory for NoDirectory {
    fn org(&self) -> Option<String> {
        None
    }
    fn app_owner(&self) -> String {
        "owner".to_owned()
    }
    fn org_role(&self, _account: &str) -> Option<OrgRole> {
        None
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        false
    }
    fn team_exists(&self, _team: &str) -> bool {
        false
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        Vec::new()
    }
}

/// An app with these open jobs (or records that cannot be read), `ada`'s running job `j1` and
/// her finished job `j9`.
struct Jobs(Result<OpenJobs, String>);

fn j1() -> JobStatus {
    JobStatus {
        state: JobState::Running,
        used: Units {
            fuel: 7,
            wall_ms: 9,
        },
        delivered: 2,
        submitter: Some("ada".to_owned()),
        reason: None,
        released: false,
        resumed: false,
        inherits: 0,
        release: APP_RELEASE.to_owned(),
        runner: String::new(),
    }
}

/// `ada`'s job that ended in `state`, released or not.
fn ended(state: JobState, released: bool) -> JobStatus {
    JobStatus {
        state,
        released,
        ..j1()
    }
}

impl Runs for Jobs {
    fn active(&self) -> Result<Vec<ActiveRun>, String> {
        Ok(Vec::new())
    }

    fn open_jobs(&self, _caller: &Caller) -> Result<OpenJobs, String> {
        self.0.clone()
    }

    fn job(&self, id: &str) -> Result<Option<JobStatus>, String> {
        let _open = self.0.clone()?;
        let ended = JobStatus {
            state: JobState::Finished,
            ..j1()
        };
        let expired = JobStatus {
            state: JobState::Failed,
            reason: Some("EXPIRED".to_owned()),
            ..j1()
        };
        Ok(match id {
            "j1" => Some(j1()),
            "j9" => Some(ended),
            _ if id.starts_with("many") => Some(JobStatus {
                state: if id.ends_with('r') {
                    JobState::Running
                } else {
                    JobState::Finished
                },
                ..j1()
            }),
            "expired" => Some(expired),
            "failed" => Some(self::ended(JobState::Failed, false)),
            "cancelled" => Some(self::ended(JobState::Cancelled, false)),
            "gone" => Some(self::ended(JobState::Failed, true)),
            "loaded" => Some(JobStatus {
                inherits: 500,
                ..self::ended(JobState::Failed, false)
            }),
            "packaged" => Some(JobStatus {
                runner: "com.test.load@1.0.0:run".to_owned(),
                ..self::ended(JobState::Failed, false)
            }),
            "pinned" | "pinned_ok" => Some(self::ended(JobState::Failed, false)),
            "orgrun" => Some(JobStatus {
                submitter: Some("dave".to_owned()),
                runner: "org@1.0.0:drive".to_owned(),
                ..self::ended(JobState::Failed, false)
            }),
            "resumed" => Some(JobStatus {
                resumed: true,
                ..self::ended(JobState::Failed, false)
            }),
            _ => None,
        })
    }

    fn job_pins(&self, id: &str) -> Result<Vec<(String, String)>, String> {
        let pin = |p: &str| (p.to_owned(), "1.0.0".to_owned());
        Ok(match id {
            "pinned" => vec![pin("pkg"), pin("priv")],
            "pinned_ok" => vec![pin("pkg")],
            _ => Vec::new(),
        })
    }

    fn job_receipt(&self, id: &str, evidence: bool) -> Result<Result<String, String>, String> {
        let _open = self.0.clone()?;
        Ok(if id == "j1" {
            Ok(format!("receipt:{evidence}"))
        } else if id == "huge" {
            Err(RECEIPT_TOO_LARGE.to_owned())
        } else if id == "big" {
            Ok("x".repeat(100_000))
        } else {
            Err(NO_SUCH_JOB.to_owned())
        })
    }
}

const APP_RELEASE: &str = "com.test.app@1.0.0"; // the release the app runs and its jobs were submitted under
const BUDGET: Units = Units {
    fuel: 1_000,
    wall_ms: 60_000,
};

fn abi() -> Abi {
    Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "runner": { "kind": "compute",
                "compute": { "fuel": 5, "memoryMib": 64, "wallSecs": 7, "result": "onDone" } },
            "onDone": { "kind": "call", "computeResult": true },
            "plain": { "kind": "call" },
        }
    }))
    .unwrap()
}

/// The app's files: the yaml is `files.insert(b"yaml")`, each input another.
fn files() -> MemoryFiles {
    let files = MemoryFiles::default();
    for bytes in [&b"yaml"[..], b"a", b"b"] {
        let _id = files.insert(bytes);
    }
    files
}

fn host(kind: InvocationKind, caller: Caller, open: Result<usize, String>) -> HostCore {
    let open = open.map(|all| OpenJobs {
        all,
        by_account: 0,
        kept: 0,
    });
    host_open(kind, caller, open)
}

fn host_open(kind: InvocationKind, caller: Caller, open: Result<OpenJobs, String>) -> HostCore {
    host_in(kind, caller, open, Arc::new(NoDirectory))
}

fn host_in(
    kind: InvocationKind,
    caller: Caller,
    open: Result<OpenJobs, String>,
    dir: Arc<dyn Directory>,
) -> HostCore {
    let state: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let inv = Invocation {
        kind,
        method: "m".to_owned(),
        args: Vec::new(),
        caller,
        entry_ts_ms: 1_000,
        id_term: 3,
        id_seq: 42,
        seed: [7; 32],
        timer: (kind == InvocationKind::Timer).then_some(TimerCtx {
            scheduled_ms: 1,
            previous_ms: None,
        }),
        compute: None,
    };
    HostCore::new("app", Arc::new(state), 0, inv, dir)
        .unwrap()
        .with_files(Arc::new(files()))
        .with_compute(Arc::new(abi()), Arc::new(Jobs(open)))
        .with_max_usage(Some(BUDGET))
        .with_release(APP_RELEASE.to_owned())
}

fn person() -> Caller {
    Caller::Account("ada".to_owned())
}

fn id(bytes: &[u8]) -> String {
    files().insert(bytes)
}

fn submission(max_usage: Option<Units>) -> Submission {
    Submission {
        runner: "runner".to_owned(),
        yaml: id(b"yaml"),
        inputs: vec![id(b"a"), id(b"b")],
        max_usage,
    }
}

fn submit(h: &mut HostCore, max_usage: Option<Units>) -> Result<String, String> {
    h.job_submit(submission(max_usage)).unwrap()
}

#[test]
fn a_job_is_submitted_by_logged_writes_only() {
    for kind in [
        InvocationKind::Call,
        InvocationKind::Timer,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut h = host(kind, person(), Ok(0));
        submit(&mut h, Some(BUDGET)).unwrap();
    }
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut h = host(kind, person(), Ok(0));
        h.job_submit(submission(Some(BUDGET))).unwrap_err();
    }
}

/// Every kind of caller a job could be submitted for.
fn callers() -> Vec<HostCore> {
    let through_app = host(InvocationKind::XcallDeliver, person(), Ok(0))
        .with_via(Some("other-app".to_owned()))
        .unwrap();
    vec![
        host(InvocationKind::Call, person(), Ok(0)),
        host(
            InvocationKind::Call,
            Caller::ApiKey {
                key_id: "k".to_owned(),
                account: "ada".to_owned(),
            },
            Ok(0),
        ),
        through_app,
    ]
}

/// Callers with no account a job's open-job limit could count them under.
fn callers_without_an_account() -> Vec<HostCore> {
    vec![
        host(
            InvocationKind::XcallDeliver,
            Caller::App("a".to_owned()),
            Ok(0),
        ),
        host(InvocationKind::Timer, Caller::System, Ok(0)),
        host(InvocationKind::Init, Caller::System, Ok(0)),
        host(InvocationKind::Call, Caller::Public, Ok(0)),
        host(
            InvocationKind::Call,
            Caller::Visitor {
                link: "l".to_owned(),
                key: "v".to_owned(),
            },
            Ok(0),
        ),
    ]
}

#[test]
fn a_caller_with_no_account_submits_no_job() {
    for budget in [Some(BUDGET), None] {
        for h in callers_without_an_account() {
            let mut h = h.with_max_usage(budget);
            let who = h.caller().clone();
            assert_eq!(
                submit(&mut h, None).unwrap_err(),
                JOB_SUBMITTER_UNKNOWN,
                "{who:?}"
            );
        }
    }
}

#[test]
fn every_job_needs_a_budget_its_caller_stated_a_person_included() {
    for h in callers() {
        let mut h = h.with_max_usage(None);
        let who = h.caller().clone();
        for asked in [None, Some(BUDGET)] {
            assert_eq!(
                submit(&mut h, asked).unwrap_err(),
                MAX_USAGE_REQUIRED,
                "{who:?}"
            );
        }
        let out = h.finish(Status::Ok, Vec::new(), Usage::default());
        assert!(out.job_changes.is_empty(), "{who:?}");
    }
    for asked in [None, Some(BUDGET)] {
        for mut h in callers() {
            let who = h.caller().clone();
            submit(&mut h, asked).unwrap_or_else(|e| panic!("{who:?}: {e}"));
        }
    }
}

#[test]
fn a_budget_with_a_zero_figure_is_refused() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    for bad in [
        Units { fuel: 0, ..BUDGET },
        Units {
            wall_ms: 0,
            ..BUDGET
        },
    ] {
        assert_eq!(submit(&mut h, Some(bad)).unwrap_err(), BAD_MAX_USAGE);
    }
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.job_changes.is_empty());
}

#[test]
fn a_result_method_submits_no_job() {
    let mut h = host(InvocationKind::Call, Caller::System, Ok(0));
    assert_eq!(
        submit(&mut h, Some(BUDGET)).unwrap_err(),
        NOT_IN_RESULT_METHOD
    );
}

#[test]
fn a_call_submits_at_most_one_job_with_an_id_that_has_no_dot_or_slash() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    let j = submit(&mut h, None).unwrap();
    assert!(
        j.starts_with('j') && !j.contains(['.', '/']) && j.len() <= MAX_JOB_ID_BYTES,
        "{j}"
    );
    assert_eq!(submit(&mut h, None).unwrap_err(), ONE_JOB_PER_CALL);
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.job_changes.len(), 1);
}

#[test]
fn an_account_opens_at_most_its_own_limit_and_the_app_at_most_its_bound() {
    let open = |all, by_account| OpenJobs {
        all,
        by_account,
        kept: 0,
    };
    let mut others = host_open(InvocationKind::Call, person(), Ok(open(100, 3)));
    submit(&mut others, None).unwrap();
    let kept = OpenJobs {
        kept: MAX_KEPT_JOBS_PER_SUBMITTER,
        ..OpenJobs::default()
    };
    for full in [
        open(100, MAX_OPEN_JOBS_PER_ACCOUNT),
        open(MAX_OPEN_JOBS, 0),
        kept,
    ] {
        let mut h = host_open(InvocationKind::Call, person(), Ok(full));
        assert_eq!(submit(&mut h, None).unwrap_err(), TOO_MANY_JOBS, "{full:?}");
    }
}

#[test]
fn unreadable_job_records_deny_the_submit() {
    let mut h = host(InvocationKind::Call, person(), Err("bad row".to_owned()));
    h.job_submit(submission(None)).unwrap_err();
}

#[test]
fn a_submit_reaches_the_outcome_with_a_fresh_id_only_if_the_run_ends_ok() {
    let mut a = host(InvocationKind::Call, person(), Ok(0));
    let mut b = host(InvocationKind::Call, person(), Ok(0));
    let ja = submit(&mut a, Some(BUDGET)).unwrap();
    let jb = submit(&mut b, None).unwrap();
    assert_eq!(ja, jb, "ids come from the invocation's unique ids");
    let out = a.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(
        out.job_changes,
        [JobChange::Submit {
            job: ja,
            submission: submission(Some(BUDGET)),
            methods: BTreeMap::from([(
                "runner".to_owned(),
                ComputeCaps {
                    fuel: 5,
                    memory_mib: 64,
                    wall_secs: 7,
                    result: "onDone".to_owned()
                }
            )]),
            modules: Vec::new(),
        }]
    );
    let mut failed = host(InvocationKind::Call, person(), Ok(0));
    submit(&mut failed, None).unwrap();
    let out = failed.finish(
        Status::AppError {
            code: "x".to_owned(),
            message: String::new(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert!(out.job_changes.is_empty());
}

fn submit_runner(h: &mut HostCore, runner: &str) -> Result<String, String> {
    let s = Submission {
        runner: runner.to_owned(),
        ..submission(None)
    };
    h.job_submit(s).unwrap()
}

#[test]
fn the_runner_is_a_compute_method_of_the_apps_own_component() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    for method in ["plain", "onDone", "nothing"] {
        assert_eq!(
            submit_runner(&mut h, method).unwrap_err(),
            NOT_A_COMPUTE_METHOD,
            "{method}"
        );
    }
    let long = "r".repeat(MAX_MODULE_REF_BYTES + 1);
    for runner in [
        "",
        "pkg@abc:runner",
        "pkg@1.0:runner",
        "pkg@>=1.0.0:runner",
        "pkg@1.0.0:",
        "@1.0.0:runner",
        "pkg@1.0.0:a:b",
        "pkg@1.0.0:a@1:b",
        "pkg@1.0.0:a@1",
        "pkg@1.0.0:a/b",
        "pkg/x@1.0.0:runner",
        "a/b",
        "pkg:runner",
        "runner@abc",
        long.as_str(),
    ] {
        assert_eq!(
            submit_runner(&mut h, runner).unwrap_err(),
            BAD_RUNNER,
            "{runner}"
        );
    }
    let mut none = host(InvocationKind::Call, person(), Ok(0)).with_compute_component(false);
    assert_eq!(
        submit_runner(&mut none, "runner").unwrap_err(),
        NO_COMPUTE_COMPONENT
    );
    submit_runner(&mut h, "runner").unwrap();
}

fn submit_files(h: &mut HostCore, yaml: &str, inputs: &[String]) -> Result<String, String> {
    let s = Submission {
        yaml: yaml.to_owned(),
        inputs: inputs.to_vec(),
        ..submission(None)
    };
    h.job_submit(s).unwrap()
}

#[test]
fn the_yaml_and_inputs_are_files_the_app_holds_each_input_named_once() {
    let call = || host(InvocationKind::Call, person(), Ok(0));
    let (yaml, a, b) = (id(b"yaml"), id(b"a"), id(b"b"));
    let missing = id(b"not the app's");
    let refused = [
        (missing.clone(), vec![a.clone()], JOB_FILE_MISSING),
        (yaml.clone(), vec![a.clone(), missing], JOB_FILE_MISSING),
        (
            yaml.clone(),
            vec![a.clone(), b.clone(), a.clone()],
            JOB_INPUT_TWICE,
        ),
    ];
    for (y, inputs, code) in refused {
        assert_eq!(submit_files(&mut call(), &y, &inputs).unwrap_err(), code);
    }
    submit_files(&mut call(), &yaml, &[]).unwrap();
    submit_files(&mut call(), &yaml, &[yaml.clone(), a]).unwrap();
}

#[test]
fn a_file_that_goes_with_a_pipeline_runs_scope_is_neither_a_jobs_yaml_nor_an_input() {
    let files = MemoryFiles::default();
    let (yaml, a) = (files.insert(b"yaml"), files.insert(b"a"));
    let call = || host(InvocationKind::Call, person(), Ok(0)).with_files(Arc::new(files.clone()));
    submit_files(&mut call(), &yaml, std::slice::from_ref(&a)).unwrap();
    files.set_scoped(&a);
    assert_eq!(
        submit_files(&mut call(), &yaml, std::slice::from_ref(&a)).unwrap_err(),
        JOB_FILE_SCOPED
    );
    assert_eq!(
        submit_files(&mut call(), &a, &[]).unwrap_err(),
        JOB_FILE_SCOPED
    );
}

#[test]
fn a_submit_names_at_most_its_input_limit() {
    let files = MemoryFiles::default();
    let ids: Vec<String> = (0..=MAX_JOB_INPUTS)
        .map(|i| files.insert(&i.to_le_bytes()))
        .collect();
    let yaml = files.insert(b"yaml");
    let call = || host(InvocationKind::Call, person(), Ok(0)).with_files(Arc::new(files.clone()));
    assert_eq!(
        submit_files(&mut call(), &yaml, &ids).unwrap_err(),
        TOO_MANY_JOB_INPUTS
    );
    submit_files(&mut call(), &yaml, &ids[..MAX_JOB_INPUTS]).unwrap();
}

#[test]
fn every_file_a_submit_looks_up_is_charged_a_refused_ones_too() {
    let (yaml, a, b) = (id(b"yaml"), id(b"a"), id(b"b"));
    let missing = id(b"not the app's");
    let fuel = |open: OpenJobs, inputs: &[String]| {
        let mut h = host_open(InvocationKind::Call, person(), Ok(open));
        let _answer = submit_files(&mut h, &yaml, inputs);
        h.take_host_fuel()
    };
    let room = OpenJobs::default();
    let full = OpenJobs {
        all: MAX_OPEN_JOBS,
        by_account: 0,
        kept: 0,
    };
    let lookups = |n: u64| n * FUEL_STATE_ACCESS;
    let looked_up_all = fuel(full, &[a.clone(), b.clone()]);
    assert!(looked_up_all >= lookups(3), "{looked_up_all}");
    let stopped = fuel(room, &[a.clone(), missing, b]);
    assert!(
        (lookups(3)..lookups(4)).contains(&stopped),
        "yaml, a and the missing file: {stopped}"
    );
    let one = fuel(room, &[a]);
    assert!((lookups(2)..lookups(3)).contains(&one), "{one}");
}

#[test]
fn any_run_reads_a_jobs_status_and_the_read_is_charged() {
    for kind in [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Timer,
        InvocationKind::Action,
    ] {
        let mut h = host(kind, person(), Ok(0));
        assert_eq!(h.job_status("j1").unwrap(), Ok(j1()));
        assert_eq!(
            h.job_status("j2").unwrap().unwrap_err(),
            NO_SUCH_JOB,
            "{kind:?}"
        );
        assert!(h.take_host_fuel() >= 2 * FUEL_STATE_ACCESS);
    }
    let mut broken = host(InvocationKind::View, person(), Err("bad row".to_owned()));
    broken.job_status("j1").unwrap_err();
}

#[test]
fn a_jobs_receipt_is_read_in_a_view_only_and_the_read_is_charged() {
    let mut view = host(InvocationKind::View, person(), Ok(0));
    assert_eq!(
        view.job_receipt("j1", true).unwrap(),
        Ok("receipt:true".to_owned())
    );
    assert_eq!(
        view.job_receipt("j2", false).unwrap().unwrap_err(),
        NO_SUCH_JOB
    );
    assert!(view.take_host_fuel() >= 2 * FUEL_STATE_ACCESS);
    for kind in [
        InvocationKind::Call,
        InvocationKind::Timer,
        InvocationKind::Action,
        InvocationKind::Init,
    ] {
        let mut h = host(kind, person(), Ok(0));
        assert_eq!(
            h.job_receipt("j1", true).unwrap().unwrap_err(),
            RECEIPT_VIEW_ONLY,
            "{kind:?}"
        );
        assert!(h.take_host_fuel() >= FUEL_STATE_ACCESS);
    }
    let mut broken = host(InvocationKind::View, person(), Err("bad row".to_owned()));
    broken.job_receipt("j1", false).unwrap_err();
}

#[test]
fn a_receipts_read_is_charged_by_its_size() {
    let fuel = |id: &str| {
        let mut view = host(InvocationKind::View, person(), Ok(0));
        let _got = view.job_receipt(id, true).unwrap();
        view.take_host_fuel()
    };
    assert!(fuel("big") >= fuel("j1") + 100_000 * calimero_app_host::FUEL_PER_BYTE - 1_000);
}

#[test]
fn a_refused_oversize_receipt_is_charged_for_the_cap_it_scanned() {
    let mut view = host(InvocationKind::View, person(), Ok(0));
    assert_eq!(
        view.job_receipt("huge", true).unwrap().unwrap_err(),
        RECEIPT_TOO_LARGE
    );
    assert!(view.take_host_fuel() >= MAX_RECEIPT_BYTES as u64 * calimero_app_host::FUEL_PER_BYTE);
}

#[test]
fn a_view_reads_why_a_job_ended_and_the_read_is_charged() {
    {
        let mut h = host(InvocationKind::Call, person(), Ok(0));
        assert_eq!(
            h.job_reason("expired").unwrap().unwrap_err(),
            REASON_VIEW_ONLY,
            "a logged run never reads a runner's text"
        );
        assert!(
            h.take_host_fuel() >= FUEL_STATE_ACCESS,
            "the refusal is charged"
        );
    }
    {
        let mut h = host(InvocationKind::View, person(), Ok(0));
        assert_eq!(
            h.job_reason("expired").unwrap(),
            Ok(Some("EXPIRED".to_owned()))
        );
        assert_eq!(
            h.job_reason("j1").unwrap(),
            Ok(None),
            "a running job has none"
        );
        assert_eq!(
            h.job_reason("j9").unwrap(),
            Ok(None),
            "a finished job has none"
        );
        assert_eq!(h.job_reason("j2").unwrap().unwrap_err(), NO_SUCH_JOB);
        assert!(h.take_host_fuel() >= 4 * FUEL_STATE_ACCESS);
    }
    let mut broken = host(InvocationKind::View, person(), Err("bad row".to_owned()));
    broken.job_reason("expired").unwrap_err();
}

#[test]
fn a_job_records_at_most_its_limit_of_compute_methods() {
    let with = |n: usize| {
        let methods: serde_json::Map<String, serde_json::Value> = (0..n)
            .map(|i| {
                let name = if i == 0 {
                    "runner".to_owned()
                } else {
                    format!("m{i}")
                };
                let caps = json!({ "kind": "compute",
                    "compute": { "fuel": 5, "memoryMib": 64, "wallSecs": 7, "result": "onDone" } });
                (name, caps)
            })
            .chain([(
                "onDone".to_owned(),
                json!({ "kind": "call", "computeResult": true }),
            )])
            .collect();
        let abi = Abi::from_json(&json!({ "abiVersion": 1, "methods": methods })).unwrap();
        host(InvocationKind::Call, person(), Ok(0))
            .with_compute(Arc::new(abi), Arc::new(Jobs(Ok(OpenJobs::default()))))
    };
    let mut over = with(MAX_JOB_METHODS + 1);
    assert_eq!(
        submit(&mut over, None).unwrap_err(),
        TOO_MANY_COMPUTE_METHODS
    );
    let mut at = with(MAX_JOB_METHODS);
    submit(&mut at, None).unwrap();
    let out = at.finish(Status::Ok, Vec::new(), Usage::default());
    let [JobChange::Submit { methods, .. }] = &out.job_changes[..] else {
        panic!("one submit")
    };
    assert_eq!(methods.len(), MAX_JOB_METHODS);
}

/// Installed packages: `pkg@1.0.0` a job of the app may pin, `priv@1.0.0` one it may not.
struct Packages;

impl Directory for Packages {
    fn org(&self) -> Option<String> {
        None
    }
    fn app_owner(&self) -> String {
        "owner".to_owned()
    }
    fn org_role(&self, _account: &str) -> Option<OrgRole> {
        None
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        false
    }
    fn team_exists(&self, _team: &str) -> bool {
        false
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        Vec::new()
    }
    fn job_module(
        &self,
        submitter: Option<&str>,
        package: &str,
        version: &str,
    ) -> Result<JobModule, &'static str> {
        match (package, version) {
            ("pkg", "1.0.0") => Ok(pkg_module()),
            ("priv", "1.0.0") => Err(MODULE_NOT_ALLOWED),
            ("org", "1.0.0") if submitter == Some("dave") => Ok(JobModule {
                by_org: true,
                ..pkg_module()
            }),
            ("org", "1.0.0") => Err(MODULE_NOT_ALLOWED),
            _ => Err(MODULE_UNAVAILABLE),
        }
    }
}

fn pkg_module() -> JobModule {
    JobModule {
        package: "pkg".to_owned(),
        version: "1.0.0".to_owned(),
        compute: "ab".repeat(32),
        by_org: false,
        methods: BTreeMap::from([(
            "drive".to_owned(),
            ComputeCaps {
                fuel: 9,
                memory_mib: 32,
                wall_secs: 3,
                result: String::new(),
            },
        )]),
    }
}

#[test]
fn a_package_runner_is_pinned_at_submit_by_exact_version() {
    let packages = || {
        host_in(
            InvocationKind::Call,
            person(),
            Ok(OpenJobs::default()),
            Arc::new(Packages),
        )
        .with_compute_component(false)
    };
    for (runner, code) in [
        ("priv@1.0.0:drive", MODULE_NOT_ALLOWED),
        ("pkg@1.0.1:drive", MODULE_UNAVAILABLE),
        ("pkg@1.0.0:runner", NOT_A_COMPUTE_METHOD),
    ] {
        assert_eq!(
            submit_runner(&mut packages(), runner).unwrap_err(),
            code,
            "{runner}"
        );
    }
    let mut own = host(InvocationKind::Call, person(), Ok(0));
    submit_runner(&mut own, "runner").unwrap();
    let base = own.take_host_fuel();
    let mut h = packages();
    submit_runner(&mut h, "pkg@1.0.0:drive").unwrap();
    assert!(
        h.take_host_fuel() >= base + FUEL_STATE_ACCESS,
        "the lookup is charged"
    );
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    let [JobChange::Submit { modules, .. }] = &out.job_changes[..] else {
        panic!("one submit")
    };
    assert_eq!(modules, &[pkg_module()]);
}

#[test]
fn a_package_is_asked_for_the_account_whose_call_submits_even_through_another_app() {
    let packages = |kind, caller| {
        let h = host_in(kind, caller, Ok(OpenJobs::default()), Arc::new(Packages));
        h.with_compute_component(false)
    };
    let dave = || Caller::Account("dave".to_owned());
    let mut direct = packages(InvocationKind::Call, dave());
    submit_runner(&mut direct, "org@1.0.0:drive").unwrap();
    let out = direct.finish(Status::Ok, Vec::new(), Usage::default());
    let [JobChange::Submit { modules, .. }] = &out.job_changes[..] else {
        panic!("one submit")
    };
    assert!(modules[0].by_org);

    // Another app that dave called delivers his call: the run's caller is dave, so the rule holds.
    let mut delivered = packages(InvocationKind::XcallDeliver, dave())
        .with_via(Some("front".to_owned()))
        .unwrap();
    submit_runner(&mut delivered, "org@1.0.0:drive").unwrap();

    assert_eq!(
        submit_runner(
            &mut packages(InvocationKind::Call, person()),
            "org@1.0.0:drive"
        )
        .unwrap_err(),
        MODULE_NOT_ALLOWED,
        "another account"
    );
    for (kind, caller) in [
        (InvocationKind::Timer, Caller::System),
        (
            InvocationKind::XcallDeliver,
            Caller::App("front".to_owned()),
        ),
    ] {
        assert_eq!(
            submit_runner(&mut packages(kind, caller), "org@1.0.0:drive").unwrap_err(),
            JOB_SUBMITTER_UNKNOWN,
            "no account submits no job"
        );
    }
}

#[test]
fn the_submitter_cancels_its_running_job_once_from_a_logged_write() {
    for mut h in callers() {
        assert_eq!(h.job_cancel("j1").unwrap(), Ok(()));
        assert_eq!(
            h.job_cancel("j1").unwrap(),
            Ok(()),
            "a repeat records nothing more"
        );
        let out = h.finish(Status::Ok, Vec::new(), Usage::default());
        assert_eq!(out.job_changes, [JobChange::Cancel { job: "j1".into() }]);
    }
}

#[test]
fn only_the_submitter_cancels_and_only_a_running_job() {
    let other = Caller::Account("bob".to_owned());
    let mut h = host(InvocationKind::Call, other, Ok(0));
    assert_eq!(h.job_cancel("j1").unwrap().unwrap_err(), NOT_THE_SUBMITTER);
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    assert_eq!(h.job_cancel("j9").unwrap().unwrap_err(), JOB_ENDED);
    assert_eq!(h.job_cancel("jx").unwrap().unwrap_err(), NO_SUCH_JOB);
    for mut h in callers_without_an_account() {
        assert_eq!(h.job_cancel("j1").unwrap().unwrap_err(), NOT_THE_SUBMITTER);
    }
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.job_changes.is_empty());
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut h = host(kind, person(), Ok(0));
        h.job_cancel("j1").unwrap_err();
    }
    let mut broken = host(InvocationKind::Call, person(), Err("bad row".to_owned()));
    broken.job_cancel("j1").unwrap_err();
}

#[test]
fn the_submitter_releases_its_ended_job_once_from_a_logged_write() {
    for mut h in callers() {
        assert_eq!(h.job_release("j9").unwrap(), Ok(()));
        assert_eq!(
            h.job_release("j9").unwrap(),
            Ok(()),
            "a repeat records nothing more"
        );
        let out = h.finish(Status::Ok, Vec::new(), Usage::default());
        assert_eq!(out.job_changes, [JobChange::Release { job: "j9".into() }]);
    }
}

#[test]
fn only_the_submitter_releases_and_only_an_ended_job() {
    let other = Caller::Account("bob".to_owned());
    let mut h = host(InvocationKind::Call, other, Ok(0));
    assert_eq!(h.job_release("j9").unwrap().unwrap_err(), NOT_THE_SUBMITTER);
    assert_eq!(h.job_release("j1").unwrap().unwrap_err(), NOT_THE_SUBMITTER);
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    assert_eq!(h.job_release("j1").unwrap().unwrap_err(), JOB_RUNNING);
    for mut h in callers_without_an_account() {
        assert_eq!(h.job_release("j9").unwrap().unwrap_err(), NOT_THE_SUBMITTER);
    }
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.job_changes.is_empty());
}

#[test]
fn releasing_a_job_that_is_gone_answers_ok_and_records_nothing() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    assert_eq!(h.job_release("jx").unwrap(), Ok(()));
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.job_changes.is_empty());
}

#[test]
fn a_release_is_for_logged_writes_and_charges_its_read() {
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut h = host(kind, person(), Ok(0));
        h.job_release("j9").unwrap_err();
    }
    let mut broken = host(InvocationKind::Call, person(), Err("bad row".to_owned()));
    broken.job_release("j9").unwrap_err();
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    let base = h.take_host_fuel();
    h.job_release("j9").unwrap().unwrap();
    assert!(h.take_host_fuel() >= base + FUEL_STATE_ACCESS);
}

#[test]
fn a_call_records_at_most_its_limit_of_cancels_and_releases_together() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    for i in 0..MAX_JOB_ENDINGS_PER_CALL {
        if i % 2 == 0 {
            assert_eq!(h.job_release(&format!("many{i}")).unwrap(), Ok(()));
        } else {
            assert_eq!(h.job_cancel(&format!("many{i}r")).unwrap(), Ok(()));
        }
    }
    assert_eq!(
        h.job_release("many0").unwrap(),
        Ok(()),
        "a repeat is no more"
    );
    assert_eq!(h.job_cancel("many1r").unwrap(), Ok(()));
    let over = h.job_release("many-release").unwrap().unwrap_err();
    assert_eq!(over, TOO_MANY_JOB_ENDINGS);
    let over = h.job_cancel("many-cancelr").unwrap().unwrap_err();
    assert_eq!(over, TOO_MANY_JOB_ENDINGS);
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.job_changes.len(), MAX_JOB_ENDINGS_PER_CALL);
}

#[test]
fn a_cancel_leaves_room_for_the_calls_one_submit() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    assert_eq!(h.job_cancel("j1").unwrap(), Ok(()));
    submit(&mut h, Some(BUDGET)).unwrap();
    assert_eq!(submit(&mut h, Some(BUDGET)).unwrap_err(), ONE_JOB_PER_CALL);
}

const LOWER: Units = Units {
    fuel: 10,
    wall_ms: 20,
};

#[test]
fn the_submitter_or_the_owner_resumes_an_ended_job_from_a_logged_write() {
    let owner = Caller::Account("owner".to_owned());
    for (caller, by_owner) in [(person(), false), (owner, true)] {
        for id in ["failed", "cancelled"] {
            let mut h = host(InvocationKind::Call, caller.clone(), Ok(0));
            let job = h.job_resume(id, Some(LOWER)).unwrap().unwrap();
            assert_eq!(
                h.job_resume(id, None).unwrap().unwrap_err(),
                ONE_JOB_PER_CALL,
                "{id}: one job per call"
            );
            let out = h.finish(Status::Ok, Vec::new(), Usage::default());
            let want = JobChange::Resume {
                job,
                of: id.to_owned(),
                max_usage: Some(LOWER),
                by_owner,
            };
            assert_eq!(out.job_changes, [want], "{id}");
        }
    }
}

#[test]
fn the_owner_resumes_only_in_a_call_no_other_app_made() {
    let through = |caller: Caller| {
        let h = host(InvocationKind::XcallDeliver, caller, Ok(0));
        h.with_via(Some("other-app".to_owned())).unwrap()
    };
    let mut h = through(Caller::Account("owner".to_owned()));
    assert_eq!(
        h.job_resume("failed", None).unwrap().unwrap_err(),
        NOT_THE_SUBMITTER
    );
    let mut h = through(person());
    let answer = h.job_resume("failed", None).unwrap();
    assert_ne!(answer, Err(NOT_THE_SUBMITTER.to_owned()), "its submitter");
}

#[test]
fn a_resume_is_refused_once_the_app_runs_another_release() {
    let resume = |release: &str| {
        let h = host(InvocationKind::Call, person(), Ok(0));
        h.with_release(release.to_owned())
            .job_resume("failed", None)
            .unwrap()
    };
    assert_eq!(
        resume("com.test.app@2.0.0"),
        Err(RELEASE_CHANGED.to_owned())
    );
    assert!(
        resume(APP_RELEASE).is_ok(),
        "the release it was submitted under"
    );
}

#[test]
fn a_resume_judges_its_runner_module_for_the_resuming_caller_as_a_submit_does() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    let refused = h.job_resume("packaged", None).unwrap().unwrap_err();
    assert_eq!(refused, MODULE_UNAVAILABLE);
}

#[test]
fn a_resume_of_an_org_private_runner_is_judged_for_the_resuming_account() {
    let resume = |account: &str| {
        let caller = Caller::Account(account.to_owned());
        let mut h = host_in(
            InvocationKind::Call,
            caller,
            Ok(OpenJobs::default()),
            Arc::new(Packages),
        );
        h.job_resume("orgrun", None).unwrap()
    };
    assert!(resume("dave").is_ok(), "the submitter, a member of the org");
    assert_eq!(
        resume("owner"),
        Err(MODULE_NOT_ALLOWED.to_owned()),
        "the owner resuming it is no member"
    );
}

#[test]
fn a_resume_judges_every_pin_the_job_holds_for_its_caller_and_names_the_one_refused() {
    let resume = |id: &str| {
        let mut h = host_in(
            InvocationKind::Call,
            person(),
            Ok(OpenJobs::default()),
            Arc::new(Packages),
        );
        let answer = h.job_resume(id, None).unwrap();
        (answer, h.take_host_fuel())
    };
    let (refused, _) = resume("pinned");
    assert_eq!(
        refused,
        Err(format!("{MODULE_NOT_ALLOWED}: priv@1.0.0")),
        "a pin the caller may not use now"
    );
    let (ok, with_pin) = resume("pinned_ok");
    assert!(ok.is_ok(), "pins still allowed: {ok:?}");
    let (_none, without) = resume("failed");
    let longer_id = u64::try_from("pinned_ok".len() - "failed".len()).unwrap();
    assert_eq!(
        with_pin,
        without + longer_id + FUEL_STATE_ACCESS,
        "each pin's lookup is charged"
    );
}

#[test]
fn a_resume_is_charged_a_state_read_per_run_and_output_it_inherits() {
    let fuel = |id: &str| {
        let mut h = host(InvocationKind::Call, person(), Ok(0));
        let _job = h.job_resume(id, None).unwrap().unwrap();
        h.take_host_fuel()
    };
    assert_eq!(fuel("loaded"), fuel("failed") + 500 * FUEL_STATE_ACCESS);
}

#[test]
fn a_resume_is_refused_for_all_but_the_submitters_or_owners_ended_job_with_its_files() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    let cases = [
        ("j1", JOB_NOT_RESUMABLE),
        ("j9", JOB_NOT_RESUMABLE),
        ("resumed", JOB_NOT_RESUMABLE),
        ("gone", INPUTS_RELEASED),
        ("jx", NO_SUCH_JOB),
    ];
    for (id, code) in cases {
        assert_eq!(h.job_resume(id, None).unwrap().unwrap_err(), code, "{id}");
    }
    let zero = Units {
        fuel: 0,
        wall_ms: 1,
    };
    assert_eq!(
        h.job_resume("failed", Some(zero)).unwrap().unwrap_err(),
        BAD_MAX_USAGE
    );
    let other = Caller::Account("bob".to_owned());
    let mut bob = host(InvocationKind::Call, other, Ok(0));
    assert_eq!(
        bob.job_resume("failed", None).unwrap().unwrap_err(),
        NOT_THE_SUBMITTER,
        "neither the submitter nor the owner"
    );
    for mut h in callers_without_an_account() {
        let refused = h.job_resume("failed", None).unwrap().unwrap_err();
        assert_eq!(refused, JOB_SUBMITTER_UNKNOWN);
    }
    let mut full = host(InvocationKind::Call, person(), Ok(MAX_OPEN_JOBS));
    assert_eq!(
        full.job_resume("failed", None).unwrap().unwrap_err(),
        TOO_MANY_JOBS
    );
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.job_changes.is_empty());
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut h = host(kind, person(), Ok(0));
        h.job_resume("failed", None).unwrap_err();
    }
    let mut broken = host(InvocationKind::Call, person(), Err("bad row".to_owned()));
    broken.job_resume("failed", None).unwrap_err();
}

#[test]
fn a_resume_needs_the_budget_the_caller_stated_and_takes_the_calls_one_job() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    h.job_resume("failed", None).unwrap().unwrap();
    assert_eq!(submit(&mut h, Some(BUDGET)).unwrap_err(), ONE_JOB_PER_CALL);
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    submit(&mut h, Some(BUDGET)).unwrap();
    assert_eq!(
        h.job_resume("failed", None).unwrap().unwrap_err(),
        ONE_JOB_PER_CALL
    );
    for h in callers() {
        let mut h = h.with_max_usage(None);
        assert_eq!(
            h.job_resume("failed", Some(LOWER)).unwrap().unwrap_err(),
            MAX_USAGE_REQUIRED
        );
    }
}
