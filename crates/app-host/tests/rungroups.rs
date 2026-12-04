//! The host core's policy for creating run groups.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use calimero_app_host::{
    Abi, ActiveRun, Caller, Directory, FileError, FileInfo, FileRead, FileWrite, Files,
    GroupChange, GroupInfo, GroupInput, GroupLink, GroupPolicy, GroupSplice, HostCore, Invocation,
    InvocationKind, Limits, OpenGroups, OrgRole, Runs, SpliceSource, Status, TimerCtx, Units,
    Usage, BAD_FILE_BYTES, BAD_LABEL, BAD_MAX_USAGE, BAD_SPLICE, BUDGET_EXHAUSTED,
    FUEL_STATE_ACCESS, GROUP_CREATOR_UNKNOWN, INDEX_TAKEN, INPUT_NOT_IN_GROUP, INPUT_NOT_NAMEABLE,
    INPUT_TOO_LARGE, MAX_FINAL_LABELS, MAX_GROUP_ID_BYTES, MAX_GROUP_INPUTS, MAX_GROUP_LABELS,
    MAX_GROUP_RUNS, MAX_GROUP_RUN_INPUTS, MAX_LABEL_BYTES, MAX_OPEN_GROUPS,
    MAX_OPEN_GROUPS_PER_CREATOR, MAX_RUN_INPUTS, MAX_RUN_INPUT_BYTES, MAX_SPLICES,
    MAX_STARTS_PER_RUN, MAX_USAGE_REQUIRED, NOT_A_COMPUTE_METHOD, NOT_IN_RESULT_METHOD,
    NO_ACTIVE_RUN, NO_SUCH_GROUP, ONE_GROUP_PER_CALL, RUN_DUPLICATE_INPUT, RUN_INPUTS_TOO_LARGE,
    RUN_TOO_MANY_INPUTS, SELECTOR_NOT_READY, TOO_MANY_FINAL_LABELS, TOO_MANY_GROUPS,
    TOO_MANY_GROUP_INPUTS, TOO_MANY_GROUP_RUNS, TOO_MANY_LABELS,
};
use serde_json::json;
use sha2::{Digest, Sha256};

const FILE_BYTES: u64 = 1 << 20; // the policy's bytes per file in these tests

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

/// The app's run records as a test sets them.
#[derive(Clone, Default)]
struct Records {
    open: OpenGroups,
    unreadable: bool,
    groups: BTreeMap<String, GroupInfo>,
    ending: Option<String>,
    /// How many item rows a run's positional inputs read to expand, and why they do not, if
    /// they do not; none reads no row.
    expansion: Option<(u32, Option<&'static str>)>,
    /// The app's active runs.
    active: Vec<ActiveRun>,
    /// How many more item rows a run's splices read, and why they cannot apply, if they cannot.
    splice_ready: Option<(u32, Option<&'static str>)>,
}

impl Runs for Records {
    fn active(&self) -> Result<Vec<ActiveRun>, String> {
        Ok(self.active.clone())
    }

    fn open_groups(&self, _creator: &Caller) -> Result<OpenGroups, String> {
        if self.unreadable {
            return Err("bad row".to_owned());
        }
        Ok(self.open)
    }

    fn group(&self, id: &str) -> Result<Option<GroupInfo>, String> {
        Ok(self.groups.get(id).cloned())
    }

    fn ending_group(&self) -> Option<String> {
        self.ending.clone()
    }

    fn inputs_ready(
        &self,
        _id: &str,
        _inputs: &[GroupInput],
    ) -> Result<(u32, Option<&'static str>), String> {
        Ok(self.expansion.unwrap_or((0, None)))
    }

    fn splices_ready(
        &self,
        _id: &str,
        _args: &[u8],
        _splices: &[GroupSplice],
        _input_count: usize,
        rows: u32,
    ) -> Result<(u32, Option<&'static str>), String> {
        let (more, refused) = self.splice_ready.unwrap_or((0, None));
        Ok((rows + more, refused))
    }
}

/// A file store in which the caller may name exactly `0`'s ids, each `1` bytes long.
struct Nameable(Vec<String>, u64);

impl Files for Nameable {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Failed("none".to_owned()))
    }

    fn info(&self, id: &str) -> Option<FileInfo> {
        self.0.iter().any(|n| n == id).then(|| FileInfo {
            size: self.1,
            sha256: vec![0; 32],
            content_type: String::new(),
        })
    }

    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Failed("none".to_owned()))
    }

    fn nameable(&self, id: &str, _caller: &Caller) -> bool {
        self.0.iter().any(|n| n == id)
    }
}

const BUDGET: Units = Units {
    fuel: 1_000,
    wall_ms: 60_000,
};

fn host(kind: InvocationKind, caller: Caller, open: Result<usize, String>) -> HostCore {
    let open = open.map(|all| OpenGroups { all, by_creator: 0 });
    host_open(kind, caller, open)
}

fn host_open(kind: InvocationKind, caller: Caller, open: Result<OpenGroups, String>) -> HostCore {
    let records = match open {
        Ok(open) => Records {
            open,
            ..Records::default()
        },
        Err(_) => Records {
            unreadable: true,
            ..Records::default()
        },
    };
    host_with(kind, caller, records)
}

fn host_with(kind: InvocationKind, caller: Caller, records: Records) -> HostCore {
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
    HostCore::new("app", Arc::new(state), 0, inv, Arc::new(NoDirectory))
        .unwrap()
        .with_compute(abi(), Arc::new(records))
        .with_max_usage(Some(BUDGET))
}

fn abi() -> Abi {
    Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "digest": { "kind": "compute",
                "compute": { "fuel": 5, "memoryMib": 64, "wallSecs": 7, "result": "onDone" } },
            "onDone": { "kind": "call", "computeResult": true },
        }
    }))
    .unwrap()
}

fn person() -> Caller {
    Caller::Account("ada".to_owned())
}

fn policy(max_usage: Option<Units>) -> GroupPolicy {
    GroupPolicy {
        max_usage,
        inputs: Vec::new(),
        max_file_bytes: FILE_BYTES,
        final_labels: Vec::new(),
    }
}

fn create(h: &mut HostCore, max_usage: Option<Units>) -> Result<String, String> {
    h.group_create(policy(max_usage)).unwrap()
}

#[test]
fn a_group_is_created_by_logged_writes_only() {
    for kind in [
        InvocationKind::Call,
        InvocationKind::Timer,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut h = host(kind, person(), Ok(0));
        create(&mut h, Some(BUDGET)).unwrap();
    }
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut h = host(kind, person(), Ok(0));
        h.group_create(policy(Some(BUDGET))).unwrap_err();
    }
}

/// Every kind of caller a group could be created for.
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

/// Callers with no account a group's open-group limit could count them under.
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
fn a_caller_with_no_account_creates_no_group() {
    for budget in [Some(BUDGET), None] {
        for h in callers_without_an_account() {
            let mut h = h.with_max_usage(budget);
            let who = h.caller().clone();
            assert_eq!(
                create(&mut h, None).unwrap_err(),
                GROUP_CREATOR_UNKNOWN,
                "{who:?}"
            );
        }
    }
}

#[test]
fn every_group_needs_a_budget_its_caller_stated_a_person_included() {
    for h in callers() {
        let mut h = h.with_max_usage(None);
        let who = h.caller().clone();
        for asked in [None, Some(BUDGET)] {
            assert_eq!(
                create(&mut h, asked).unwrap_err(),
                MAX_USAGE_REQUIRED,
                "{who:?}"
            );
        }
        let out = h.finish(Status::Ok, Vec::new(), Usage::default());
        assert!(out.group_changes.is_empty(), "{who:?}");
    }
    for asked in [None, Some(BUDGET)] {
        for mut h in callers() {
            let who = h.caller().clone();
            create(&mut h, asked).unwrap_or_else(|e| panic!("{who:?}: {e}"));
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
        assert_eq!(create(&mut h, Some(bad)).unwrap_err(), BAD_MAX_USAGE);
    }
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.group_changes.is_empty());
}

#[test]
fn a_result_method_creates_no_group() {
    let mut h = host(InvocationKind::Call, Caller::System, Ok(0));
    assert_eq!(
        create(&mut h, Some(BUDGET)).unwrap_err(),
        NOT_IN_RESULT_METHOD
    );
}

#[test]
fn a_call_creates_at_most_one_group_with_an_id_that_has_no_dot_or_slash() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    let g = create(&mut h, None).unwrap();
    assert!(
        g.starts_with('g') && !g.contains(['.', '/']) && g.len() <= MAX_GROUP_ID_BYTES,
        "{g}"
    );
    assert_eq!(create(&mut h, None).unwrap_err(), ONE_GROUP_PER_CALL);
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.group_changes.len(), 1);
}

#[test]
fn a_creator_opens_at_most_its_own_limit_and_the_app_at_most_its_bound() {
    let open = |all, by_creator| OpenGroups { all, by_creator };
    let mut others = host_open(InvocationKind::Call, person(), Ok(open(100, 3)));
    create(&mut others, None).unwrap();
    for full in [
        open(100, MAX_OPEN_GROUPS_PER_CREATOR),
        open(MAX_OPEN_GROUPS, 0),
    ] {
        let mut h = host_open(InvocationKind::Call, person(), Ok(full));
        assert_eq!(
            create(&mut h, None).unwrap_err(),
            TOO_MANY_GROUPS,
            "{full:?}"
        );
    }
}

#[test]
fn unreadable_group_records_deny_the_create() {
    let mut h = host(InvocationKind::Call, person(), Err("bad row".to_owned()));
    h.group_create(policy(None)).unwrap_err();
}

#[test]
fn a_create_reaches_the_outcome_with_a_fresh_id_only_if_the_run_ends_ok() {
    let mut a = host(InvocationKind::Call, person(), Ok(0));
    let mut b = host(InvocationKind::Call, person(), Ok(0)).with_max_usage(Some(BUDGET));
    let ga = create(&mut a, Some(BUDGET)).unwrap();
    let gb = create(&mut b, None).unwrap();
    assert_eq!(ga, gb, "ids come from the invocation's unique ids");
    let out = a.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(
        out.group_changes,
        [GroupChange::Create {
            group: ga,
            policy: policy(Some(BUDGET))
        }]
    );
    let mut failed = host(InvocationKind::Call, person(), Ok(0));
    create(&mut failed, None).unwrap();
    let out = failed.finish(
        Status::AppError {
            code: "x".to_owned(),
            message: String::new(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert!(out.group_changes.is_empty());
}

/// Records with group `g` open, created by `principal` (through `via`), with `left` of its budget.
fn group_of(principal: Caller, via: Option<&str>, left: Units) -> Records {
    let info = GroupInfo {
        principal,
        via: via.map(str::to_owned),
        open: true,
        left,
        next: BTreeMap::new(),
        file_bytes: FILE_BYTES,
    };
    Records {
        groups: BTreeMap::from([("g".to_owned(), info)]),
        ..Records::default()
    }
}

fn link(label: &str, index: u32) -> GroupLink {
    GroupLink {
        group: "g".to_owned(),
        label: label.to_owned(),
        index,
    }
}

fn start_in(h: &mut HostCore, label: &str, index: u32) -> Result<String, String> {
    h.compute_start_in(link(label, index), "digest", b"{}", &[], &[], None)
        .unwrap()
}

#[test]
fn a_group_run_takes_its_labels_next_index_and_any_other_is_index_taken() {
    let mut records = group_of(person(), None, BUDGET);
    records.groups.values_mut().for_each(|g| {
        g.next = BTreeMap::from([("resize".to_owned(), 3)]);
    });
    let mut h = host_with(InvocationKind::Call, person(), records);
    for taken in [0, 2, 4] {
        assert_eq!(
            start_in(&mut h, "resize", taken).unwrap_err(),
            INDEX_TAKEN,
            "{taken}"
        );
    }
    assert_eq!(start_in(&mut h, "resize", 3).unwrap(), "g.resize.3");
    assert_eq!(
        start_in(&mut h, "resize", 3).unwrap_err(),
        INDEX_TAKEN,
        "taken by this run"
    );
    start_in(&mut h, "resize", 4).unwrap();
    start_in(&mut h, "other", 0).unwrap();
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    let links: Vec<_> = out.compute_starts.iter().map(|s| s.group.clone()).collect();
    assert_eq!(
        links,
        [
            Some(link("resize", 3)),
            Some(link("resize", 4)),
            Some(link("other", 0))
        ]
    );
    assert_eq!(
        out.compute_starts[0].caps.fuel, 5,
        "the node grants from the budget"
    );
}

#[test]
fn limits_lower_a_group_runs_caps_and_never_raise_them() {
    let mut h = host_with(
        InvocationKind::Call,
        person(),
        group_of(person(), None, BUDGET),
    );
    // The method's caps are fuel 5, 64 MiB and 7 s.
    let lower = Limits {
        fuel: 3,
        memory_mib: 32,
        wall_secs: 2,
    };
    let higher = Limits {
        fuel: 9,
        memory_mib: 128,
        wall_secs: 9,
    };
    for (i, limits) in [lower, higher].into_iter().enumerate() {
        let index = u32::try_from(i).unwrap();
        h.compute_start_in(link("a", index), "digest", b"", &[], &[], Some(limits))
            .unwrap()
            .unwrap();
    }
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    let caps: Vec<_> = (out.compute_starts.iter())
        .map(|s| (s.caps.fuel, s.caps.memory_mib, s.caps.wall_secs))
        .collect();
    assert_eq!(caps, [(3, 32, 2), (5, 64, 7)]);
}

#[test]
fn a_new_label_past_the_groups_label_limit_is_refused() {
    let mut records = group_of(person(), None, BUDGET);
    let full: BTreeMap<String, u32> = (0..MAX_GROUP_LABELS)
        .map(|i| (format!("l{i}"), 1))
        .collect();
    records
        .groups
        .values_mut()
        .for_each(|g| g.next = full.clone());
    let mut h = host_with(InvocationKind::Call, person(), records);
    assert_eq!(start_in(&mut h, "fresh", 0).unwrap_err(), TOO_MANY_LABELS);
    start_in(&mut h, "l0", 1).unwrap();
}

#[test]
fn two_new_labels_in_one_run_stop_at_the_label_limit() {
    let mut records = group_of(person(), None, BUDGET);
    let almost: BTreeMap<String, u32> = (1..MAX_GROUP_LABELS)
        .map(|i| (format!("l{i}"), 1))
        .collect();
    records
        .groups
        .values_mut()
        .for_each(|g| g.next = almost.clone());
    let mut h = host_with(InvocationKind::Call, person(), records);
    start_in(&mut h, "x", 0).unwrap();
    start_in(&mut h, "x", 1).unwrap();
    assert_eq!(start_in(&mut h, "y", 0).unwrap_err(), TOO_MANY_LABELS);
}

#[test]
fn a_group_starts_at_most_its_run_limit() {
    let half = u32::try_from(MAX_GROUP_RUNS / 2).unwrap();
    let with_next = |next: BTreeMap<String, u32>| {
        let mut records = group_of(person(), None, BUDGET);
        records
            .groups
            .values_mut()
            .for_each(|g| g.next = next.clone());
        host_with(InvocationKind::Call, person(), records)
    };
    let mut h = with_next(BTreeMap::from([
        ("a".to_owned(), half),
        ("b".to_owned(), half - 1),
    ]));
    start_in(&mut h, "b", half - 1).unwrap();
    assert_eq!(
        start_in(&mut h, "a", half).unwrap_err(),
        TOO_MANY_GROUP_RUNS
    );
    let mut h = with_next(BTreeMap::from([("a".to_owned(), u32::MAX)]));
    assert_eq!(
        start_in(&mut h, "a", u32::MAX).unwrap_err(),
        TOO_MANY_GROUP_RUNS
    );
}

#[test]
fn init_starts_no_run_in_a_group() {
    for caller in [Caller::System, person()] {
        let records = group_of(caller.clone(), None, BUDGET);
        let mut h = host_with(InvocationKind::Init, caller, records);
        assert_eq!(start_in(&mut h, "a", 0).unwrap_err(), NO_SUCH_GROUP);
    }
}

#[test]
fn only_the_creators_calls_the_groups_result_method_and_timers_start_runs_in_it() {
    let bob = Caller::Account("bob".to_owned());
    let key = Caller::ApiKey {
        key_id: "k".to_owned(),
        account: "ada".to_owned(),
    };
    let refused = [
        host_with(InvocationKind::Call, bob, group_of(person(), None, BUDGET)),
        host_with(InvocationKind::Call, key, group_of(person(), None, BUDGET)),
        host_with(
            InvocationKind::XcallDeliver,
            person(),
            group_of(person(), None, BUDGET),
        )
        .with_via(Some("other".to_owned()))
        .unwrap(),
        host_with(
            InvocationKind::Call,
            person(),
            group_of(person(), Some("other"), BUDGET),
        ),
        host_with(
            InvocationKind::Call,
            Caller::System,
            group_of(person(), None, BUDGET),
        ),
        host_with(
            InvocationKind::Call,
            Caller::System,
            Records {
                ending: Some("another".to_owned()),
                ..group_of(person(), None, BUDGET)
            },
        ),
        host_with(
            InvocationKind::Init,
            Caller::System,
            group_of(person(), None, BUDGET),
        ),
    ];
    for mut h in refused {
        let who = h.caller().clone();
        assert_eq!(
            start_in(&mut h, "a", 0).unwrap_err(),
            NO_SUCH_GROUP,
            "{who:?}"
        );
    }
    let app = Caller::App("a".to_owned());
    let allowed = [
        host_with(
            InvocationKind::Call,
            person(),
            group_of(person(), None, BUDGET),
        ),
        host_with(
            InvocationKind::XcallDeliver,
            person(),
            group_of(person(), Some("other"), BUDGET),
        )
        .with_via(Some("other".to_owned()))
        .unwrap(),
        host_with(
            InvocationKind::XcallDeliver,
            app.clone(),
            group_of(app, None, BUDGET),
        ),
        host_with(
            InvocationKind::Timer,
            Caller::System,
            group_of(person(), None, BUDGET),
        ),
        host_with(
            InvocationKind::Call,
            Caller::System,
            Records {
                ending: Some("g".to_owned()),
                ..group_of(person(), None, BUDGET)
            },
        ),
    ];
    for mut h in allowed {
        let who = h.caller().clone();
        start_in(&mut h, "a", 0).unwrap_or_else(|e| panic!("{who:?}: {e}"));
    }
}

#[test]
fn an_unknown_or_closed_group_answers_no_such_group() {
    let mut unknown = host_with(InvocationKind::Call, person(), Records::default());
    assert_eq!(start_in(&mut unknown, "a", 0).unwrap_err(), NO_SUCH_GROUP);
    let mut records = group_of(person(), None, BUDGET);
    records.groups.values_mut().for_each(|g| g.open = false);
    let mut closed = host_with(InvocationKind::Call, person(), records);
    assert_eq!(start_in(&mut closed, "a", 0).unwrap_err(), NO_SUCH_GROUP);
}

#[test]
fn a_label_is_non_empty_bounded_and_has_no_dot_or_slash() {
    let mut h = host_with(
        InvocationKind::Call,
        person(),
        group_of(person(), None, BUDGET),
    );
    let long = "x".repeat(MAX_LABEL_BYTES + 1);
    for bad in ["", "a.b", "a/b", long.as_str()] {
        assert_eq!(start_in(&mut h, bad, 0).unwrap_err(), BAD_LABEL, "{bad:?}");
    }
    start_in(&mut h, &"x".repeat(MAX_LABEL_BYTES), 0).unwrap();
}

#[test]
fn a_budget_with_nothing_left_to_grant_starts_nothing() {
    for left in [
        Units {
            fuel: 0,
            wall_ms: 60_000,
        },
        Units {
            fuel: 1_000,
            wall_ms: 999,
        },
    ] {
        let mut h = host_with(
            InvocationKind::Call,
            person(),
            group_of(person(), None, left),
        );
        assert_eq!(
            start_in(&mut h, "a", 0).unwrap_err(),
            BUDGET_EXHAUSTED,
            "{left:?}"
        );
    }
    let some = Units {
        fuel: 1,
        wall_ms: 1_000,
    };
    let mut h = host_with(
        InvocationKind::Call,
        person(),
        group_of(person(), None, some),
    );
    start_in(&mut h, "a", 0).unwrap();
}

#[test]
fn a_group_start_is_a_compute_method_and_counts_toward_the_runs_starts() {
    let mut h = host_with(
        InvocationKind::Call,
        person(),
        group_of(person(), None, BUDGET),
    );
    let refused = h
        .compute_start_in(link("a", 0), "onDone", b"", &[], &[], None)
        .unwrap();
    assert_eq!(refused.unwrap_err(), NOT_A_COMPUTE_METHOD);
    for i in 0..MAX_STARTS_PER_RUN {
        start_in(&mut h, "a", u32::try_from(i).unwrap()).unwrap();
    }
    let refused = start_in(&mut h, "a", u32::try_from(MAX_STARTS_PER_RUN).unwrap());
    assert_eq!(
        refused.unwrap_err(),
        "RUN_TOO_MANY_STARTS",
        "the library's code"
    );
    let mut view = host_with(
        InvocationKind::View,
        person(),
        group_of(person(), None, BUDGET),
    );
    view.compute_start_in(link("a", 0), "digest", b"", &[], &[], None)
        .unwrap_err();
}

fn file(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

#[test]
fn a_group_declares_at_most_its_input_limit_each_one_its_caller_may_name() {
    let creating = |inputs: Vec<String>, nameable: Vec<String>| {
        let mut h =
            host(InvocationKind::Call, person(), Ok(0)).with_files(Arc::new(Nameable(nameable, 1)));
        h.group_create(GroupPolicy {
            max_usage: None,
            inputs,
            max_file_bytes: FILE_BYTES,
            final_labels: Vec::new(),
        })
        .unwrap()
    };
    let mine = vec![file(1), file(2)];
    creating(mine.clone(), mine.clone()).unwrap();
    assert_eq!(
        creating(vec![file(1), file(3)], mine.clone()).unwrap_err(),
        INPUT_NOT_NAMEABLE
    );
    let many: Vec<String> = (0..=MAX_GROUP_INPUTS).map(|_| file(1)).collect();
    assert_eq!(creating(many, mine).unwrap_err(), TOO_MANY_GROUP_INPUTS);
}

fn start_with(records: Records, inputs: &[GroupInput]) -> (HostCore, Result<String, String>) {
    let mut h = host_with(InvocationKind::Call, person(), records);
    let r = h
        .compute_start_in(link("a", 0), "digest", b"{}", inputs, &[], None)
        .unwrap();
    (h, r)
}

#[test]
fn a_group_run_names_its_inputs_by_position_and_the_node_bounds_what_they_expand_to() {
    let at = |i| GroupInput::Declared(i);
    let with = |expansion| Records {
        expansion: Some(expansion),
        ..group_of(person(), None, BUDGET)
    };
    let (h, ok) = start_with(with((0, None)), &[at(0)]);
    ok.unwrap();
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.compute_starts[0].group_inputs, [at(0)]);
    assert!(
        out.compute_starts[0].inputs.is_empty(),
        "no id in the outcome"
    );

    for code in [INPUT_NOT_IN_GROUP, SELECTOR_NOT_READY] {
        assert_eq!(
            start_with(with((0, Some(code))), &[at(9)]).1.unwrap_err(),
            code
        );
    }
    let specs: Vec<GroupInput> = (0..=MAX_RUN_INPUTS).map(|_| at(0)).collect();
    assert_eq!(
        start_with(with((0, None)), &specs).1.unwrap_err(),
        RUN_TOO_MANY_INPUTS
    );
    // The file count is the specs' own: the host refuses it before the node reads a row.
    let wide = GroupInput::Outputs {
        label: "a".into(),
        from: 0,
        count: u32::try_from(MAX_GROUP_RUN_INPUTS).unwrap(),
    };
    assert_eq!(
        start_with(with((0, None)), &[at(0), wide]).1.unwrap_err(),
        RUN_TOO_MANY_INPUTS
    );
}

#[test]
fn the_host_judges_a_group_starts_inputs_without_their_sizes_and_charges_each_row_read() {
    let with = |rows| Records {
        expansion: Some(rows),
        ..group_of(person(), None, BUDGET)
    };
    let selector = [GroupInput::Outputs {
        label: "a".into(),
        from: 0,
        count: 1,
    }];
    let (mut few, a) = start_with(with((0, None)), &selector);
    let (mut many, b) = start_with(with((1_000, None)), &selector);
    assert_eq!(a, b, "the answer does not depend on what the node read");
    assert_eq!(
        many.take_host_fuel() - few.take_host_fuel(),
        1_000 * FUEL_STATE_ACCESS
    );
    // A refusal is charged the rows read for it too.
    let (mut refused, _) = start_with(with((700, Some(SELECTOR_NOT_READY))), &selector);
    let (mut free, _) = start_with(with((0, Some(SELECTOR_NOT_READY))), &selector);
    assert_eq!(
        refused.take_host_fuel() - free.take_host_fuel(),
        700 * FUEL_STATE_ACCESS
    );
}

/// An active run of group `g` doing `digest` over `{}`, as the node lists it.
fn group_run() -> ActiveRun {
    ActiveRun {
        run: "g.a.0".to_owned(),
        method: "digest".to_owned(),
        // As a node that hashed a group run's args would list it.
        args_sha256: Sha256::digest(b"{}").to_vec(),
        inputs: Vec::new(),
        cancel_requested: false,
        group: Some("g".to_owned()),
    }
}

#[test]
fn a_group_run_answers_no_plain_start_whatever_its_args_hold() {
    let records = Records {
        active: vec![group_run()],
        ..group_of(person(), None, BUDGET)
    };
    let mut h = host_with(InvocationKind::Call, person(), records);
    let started = h.compute_start("digest", b"{}", &[]).unwrap().unwrap();
    assert_ne!(started, "g.a.0", "a new run, never the group's");
}

#[test]
fn only_who_may_act_on_a_group_cancels_its_runs() {
    let with = || Records {
        active: vec![group_run()],
        ..group_of(person(), None, BUDGET)
    };
    let bob = Caller::Account("bob".to_owned());
    let mut h = host_with(InvocationKind::Call, bob, with());
    assert_eq!(
        h.compute_cancel("g.a.0").unwrap().unwrap_err(),
        NO_ACTIVE_RUN,
        "another's group's run is not there for bob"
    );
    let mut h = host_with(InvocationKind::Call, person(), with());
    h.compute_cancel("g.a.0").unwrap().unwrap();
}

#[test]
fn a_group_bounds_each_of_its_files_by_its_policy_and_refuses_one_past_it() {
    let creating = |max_file_bytes: u64, size: u64| {
        let mut h = host(InvocationKind::Call, person(), Ok(0))
            .with_files(Arc::new(Nameable(vec![file(1)], size)));
        h.group_create(GroupPolicy {
            max_usage: None,
            inputs: vec![file(1)],
            max_file_bytes,
            final_labels: Vec::new(),
        })
        .unwrap()
    };
    assert_eq!(creating(0, 1).unwrap_err(), BAD_FILE_BYTES);
    assert_eq!(
        creating(MAX_RUN_INPUT_BYTES + 1, 1).unwrap_err(),
        BAD_FILE_BYTES
    );
    assert_eq!(creating(4, 5).unwrap_err(), INPUT_TOO_LARGE);
    creating(5, 5).unwrap();
}

#[test]
fn a_group_starts_bytes_are_its_file_count_times_the_policys_bytes_and_a_declared_input_once() {
    let at = |i| GroupInput::Declared(i);
    let with = |file_bytes| {
        let mut records = group_of(person(), None, BUDGET);
        records.groups.get_mut("g").unwrap().file_bytes = file_bytes;
        records
    };
    let cap = MAX_RUN_INPUT_BYTES / 2;
    start_with(with(cap), &[at(0), at(1)]).1.unwrap();
    assert_eq!(
        start_with(with(cap + 1), &[at(0), at(1)]).1.unwrap_err(),
        RUN_INPUTS_TOO_LARGE,
        "two files of the cap, whatever they hold"
    );
    assert_eq!(
        start_with(with(1), &[at(0), at(0)]).1.unwrap_err(),
        RUN_DUPLICATE_INPUT
    );
}

fn splice(n: u32) -> GroupSplice {
    GroupSplice {
        pointer: format!("/s{n}"),
        source: SpliceSource::Results {
            label: "a".to_owned(),
            from: n,
            count: 1,
        },
        list: false,
    }
}

#[test]
fn a_group_start_takes_at_most_its_splice_limit_and_the_node_judges_each_splice() {
    let with = |ready| Records {
        splice_ready: Some(ready),
        ..group_of(person(), None, BUDGET)
    };
    let starting = |records: Records, splices: &[GroupSplice]| {
        let mut h = host_with(InvocationKind::Call, person(), records);
        let r = h
            .compute_start_in(link("a", 0), "digest", b"{}", &[], splices, None)
            .unwrap();
        (h, r)
    };
    let many: Vec<GroupSplice> = (0..=u32::try_from(MAX_SPLICES).unwrap())
        .map(splice)
        .collect();
    assert_eq!(starting(with((0, None)), &many).1.unwrap_err(), BAD_SPLICE);
    for code in [BAD_SPLICE, SELECTOR_NOT_READY] {
        assert_eq!(
            starting(with((0, Some(code))), &[splice(0)]).1.unwrap_err(),
            code
        );
    }
    let (h, ok) = starting(with((0, None)), &[splice(0)]);
    ok.unwrap();
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.compute_starts[0].splices, [splice(0)]);
    assert_eq!(
        out.compute_starts[0].args, b"{}",
        "the args the driver wrote, unspliced"
    );
}

#[test]
fn a_group_starts_inputs_and_splices_share_one_charged_row_count() {
    let with = |inputs: u32, splices: (u32, Option<&'static str>)| Records {
        expansion: Some((inputs, None)),
        splice_ready: Some(splices),
        ..group_of(person(), None, BUDGET)
    };
    let starting = |records: Records| {
        let mut h = host_with(InvocationKind::Call, person(), records);
        let r = h
            .compute_start_in(link("a", 0), "digest", b"{}", &[], &[splice(0)], None)
            .unwrap();
        (h.take_host_fuel(), r)
    };
    let (none, _) = starting(with(0, (0, None)));
    let (both, ok) = starting(with(300, (200, None)));
    ok.unwrap();
    assert_eq!(
        both - none,
        500 * FUEL_STATE_ACCESS,
        "inputs and splices, once"
    );
    let (refused, r) = starting(with(300, (200, Some(SELECTOR_NOT_READY))));
    assert_eq!(r.unwrap_err(), SELECTOR_NOT_READY);
    assert_eq!(
        refused - none,
        500 * FUEL_STATE_ACCESS,
        "a refusal is charged too"
    );
}

#[test]
fn a_group_names_at_most_its_final_label_limit_each_a_valid_label() {
    let creating = |final_labels: Vec<String>| {
        let mut h = host(InvocationKind::Call, person(), Ok(0));
        let r = h
            .group_create(GroupPolicy {
                max_usage: None,
                inputs: Vec::new(),
                max_file_bytes: FILE_BYTES,
                final_labels,
            })
            .unwrap();
        (h, r)
    };
    let many: Vec<String> = (0..=MAX_FINAL_LABELS).map(|i| format!("l{i}")).collect();
    assert_eq!(creating(many).1.unwrap_err(), TOO_MANY_FINAL_LABELS);
    assert_eq!(creating(vec!["a.b".to_owned()]).1.unwrap_err(), BAD_LABEL);
    let (h, ok) = creating(vec!["out".to_owned()]);
    ok.unwrap();
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(matches!(
        &out.group_changes[..],
        [GroupChange::Create { policy, .. }] if policy.final_labels == ["out"]
    ));
}

#[test]
fn only_who_may_start_runs_in_a_group_closes_one_of_its_labels() {
    let bob = Caller::Account("bob".to_owned());
    let mut other = host_with(InvocationKind::Call, bob, group_of(person(), None, BUDGET));
    assert_eq!(
        other.group_close_label("g", "out").unwrap().unwrap_err(),
        NO_SUCH_GROUP
    );
    let mut unknown = host_with(
        InvocationKind::Call,
        person(),
        group_of(person(), None, BUDGET),
    );
    assert_eq!(
        unknown
            .group_close_label("nope", "out")
            .unwrap()
            .unwrap_err(),
        NO_SUCH_GROUP
    );
    assert_eq!(
        unknown.group_close_label("g", "a.b").unwrap().unwrap_err(),
        BAD_LABEL
    );
    let mut view = host_with(
        InvocationKind::View,
        person(),
        group_of(person(), None, BUDGET),
    );
    view.group_close_label("g", "out").unwrap_err();
    let mut creator = host_with(
        InvocationKind::Call,
        person(),
        group_of(person(), None, BUDGET),
    );
    creator.group_close_label("g", "out").unwrap().unwrap();
    let out = creator.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(
        out.group_changes,
        [GroupChange::CloseLabel {
            group: "g".to_owned(),
            label: "out".to_owned()
        }]
    );
}
