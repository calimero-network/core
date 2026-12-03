//! The host core's policy for creating run groups.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use calimero_app_host::{
    ActiveRun, Caller, Directory, GroupChange, GroupPolicy, HostCore, Invocation, InvocationKind,
    OrgRole, Runs, Status, TimerCtx, Units, Usage, BAD_MAX_USAGE, MAX_OPEN_GROUPS,
    MAX_USAGE_REQUIRED, NOT_IN_RESULT_METHOD, TOO_MANY_GROUPS,
};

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

/// An app with `0` groups open, or with records that cannot be read.
struct Open(Result<usize, String>);

impl Runs for Open {
    fn active(&self) -> Result<Vec<ActiveRun>, String> {
        Ok(Vec::new())
    }

    fn open_groups(&self) -> Result<usize, String> {
        self.0.clone()
    }
}

const BUDGET: Units = Units {
    fuel: 1_000,
    wall_ms: 60_000,
};

fn host(kind: InvocationKind, caller: Caller, open: Result<usize, String>) -> HostCore {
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
        .with_compute(calimero_app_host::Abi::default(), Arc::new(Open(open)))
        .with_max_usage(Some(BUDGET))
}

fn person() -> Caller {
    Caller::Account("ada".to_owned())
}

fn policy(max_usage: Option<Units>) -> GroupPolicy {
    GroupPolicy { max_usage }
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
        host(
            InvocationKind::XcallDeliver,
            Caller::App("a".to_owned()),
            Ok(0),
        ),
        through_app,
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
    for mut h in callers() {
        let who = h.caller().clone();
        create(&mut h, None).unwrap_or_else(|e| panic!("{who:?}: {e}"));
        create(&mut h, Some(BUDGET)).unwrap_or_else(|e| panic!("{who:?}: {e}"));
    }
}

#[test]
fn a_visitor_creates_a_group_only_under_the_budget_it_stated() {
    let visitor = || {
        host(
            InvocationKind::Call,
            Caller::Visitor {
                link: "l".to_owned(),
                key: "v".to_owned(),
            },
            Ok(0),
        )
    };
    let mut none = visitor().with_max_usage(None);
    assert_eq!(create(&mut none, None).unwrap_err(), MAX_USAGE_REQUIRED);
    let mut stated = visitor();
    create(&mut stated, None).unwrap();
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
fn groups_stop_at_the_open_limit_counting_this_runs_creates() {
    let mut h = host(InvocationKind::Call, person(), Ok(MAX_OPEN_GROUPS - 2));
    create(&mut h, None).unwrap();
    create(&mut h, None).unwrap();
    assert_eq!(create(&mut h, None).unwrap_err(), TOO_MANY_GROUPS);
}

#[test]
fn unreadable_group_records_deny_the_create() {
    let mut h = host(InvocationKind::Call, person(), Err("bad row".to_owned()));
    h.group_create(policy(None)).unwrap_err();
}

#[test]
fn a_create_reaches_the_outcome_with_a_fresh_id_only_if_the_run_ends_ok() {
    let mut h = host(InvocationKind::Call, person(), Ok(0));
    let a = create(&mut h, Some(BUDGET)).unwrap();
    let b = create(&mut h, None).unwrap();
    assert!(a.starts_with('g') && a != b, "{a} {b}");
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(
        out.group_changes,
        [
            GroupChange::Create {
                group: a,
                policy: policy(Some(BUDGET))
            },
            GroupChange::Create {
                group: b,
                policy: policy(None)
            },
        ]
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
