//! The host core's policy for creating run groups.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use calimero_app_host::{
    ActiveRun, Caller, Directory, GroupChange, GroupPolicy, HostCore, Invocation, InvocationKind,
    OpenGroups, OrgRole, Runs, Status, TimerCtx, Units, Usage, BAD_MAX_USAGE,
    GROUP_CREATOR_UNKNOWN, MAX_GROUP_ID_BYTES, MAX_OPEN_GROUPS, MAX_OPEN_GROUPS_PER_CREATOR,
    MAX_USAGE_REQUIRED, NOT_IN_RESULT_METHOD, ONE_GROUP_PER_CALL, TOO_MANY_GROUPS,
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
struct Open(Result<OpenGroups, String>);

impl Runs for Open {
    fn active(&self) -> Result<Vec<ActiveRun>, String> {
        Ok(Vec::new())
    }

    fn open_groups(&self, _creator: &Caller) -> Result<OpenGroups, String> {
        self.0.clone()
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
