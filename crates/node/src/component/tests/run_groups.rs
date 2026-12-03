//! How a replica applies run group changes: the creator is the entry's caller, and every rule
//! the host core checked is judged again from the entry alone.

use super::runs::{job_key, World};
use super::*;
use crate::component::budget::{Budget, Units};
use crate::component::run_groups::{GroupChange, GroupPolicy, GroupState};

const BUDGET: Units = Units {
    fuel: 1_000,
    wall_ms: 60_000,
};

fn person() -> Caller {
    Caller::Account {
        account: "ada".into(),
    }
}

fn create(group: &str, max_usage: Option<Units>) -> GroupChange {
    GroupChange::Create {
        group: group.into(),
        policy: GroupPolicy { max_usage },
    }
}

/// A call by `caller`, through `via` when set, whose outcome carries `changes`.
fn call_with(w: &mut World, caller: Caller, via: Option<&str>, changes: Vec<GroupChange>) {
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.caller = caller;
    c.via = via.map(str::to_owned);
    c.outcome.group_changes = changes;
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
}

#[test]
fn a_group_records_the_entrys_caller_as_its_creator_and_its_budget() {
    let mut w = World::new();
    call_with(&mut w, person(), None, vec![create("g1", None)]);
    let key = Caller::ApiKey {
        key: "k".into(),
        account: "ada".into(),
    };
    call_with(&mut w, key.clone(), None, vec![create("g2", Some(BUDGET))]);
    call_with(
        &mut w,
        person(),
        Some("other"),
        vec![create("g3", Some(BUDGET))],
    );

    let g1 = w.r.machine.run_group("g1").unwrap();
    assert_eq!((g1.principal, g1.via, g1.budget), (person(), None, None));
    assert_eq!(g1.state, GroupState::Open);
    let g2 = w.r.machine.run_group("g2").unwrap();
    assert_eq!((g2.principal, g2.budget), (key, Some(Budget::new(BUDGET))));
    let g3 = w.r.machine.run_group("g3").unwrap();
    assert_eq!((g3.principal, g3.via.as_deref()), (person(), Some("other")));
    let open: Vec<&str> =
        w.r.machine
            .state
            .component
            .head
            .open_groups
            .iter()
            .map(String::as_str)
            .collect();
    assert_eq!(open, ["g1", "g2", "g3"]);
}

#[test]
fn a_create_that_breaks_a_rule_is_dropped_at_apply() {
    let mut w = World::new();
    let key = Caller::ApiKey {
        key: "k".into(),
        account: "ada".into(),
    };
    let app = Caller::App { app: "a".into() };
    let zero = Units { fuel: 0, ..BUDGET };
    call_with(&mut w, key, None, vec![create("gkey", None)]);
    call_with(&mut w, app, None, vec![create("gapp", None)]);
    call_with(&mut w, Caller::System, None, vec![create("gsys", None)]);
    call_with(&mut w, person(), Some("other"), vec![create("gvia", None)]);
    call_with(&mut w, person(), None, vec![create("gzero", Some(zero))]);
    call_with(&mut w, person(), None, vec![create("nog", None)]);
    for g in ["gkey", "gapp", "gsys", "gvia", "gzero", "nog"] {
        assert!(w.r.machine.run_group(g).is_none(), "{g} was created");
    }
    assert!(w.r.machine.state.component.head.open_groups.is_empty());
}

#[test]
fn a_known_group_id_is_not_created_again() {
    let mut w = World::new();
    call_with(&mut w, person(), None, vec![create("g1", Some(BUDGET))]);
    let other = Caller::Account {
        account: "bob".into(),
    };
    call_with(&mut w, other, None, vec![create("g1", None)]);
    let g1 = w.r.machine.run_group("g1").unwrap();
    assert_eq!(
        (g1.principal, g1.budget),
        (person(), Some(Budget::new(BUDGET)))
    );
}

#[test]
fn open_groups_stop_at_their_limit_at_apply() {
    let mut w = World::new();
    let changes = (0..=calimero_app_host::MAX_OPEN_GROUPS)
        .map(|i| create(&format!("g{i}"), None))
        .collect();
    call_with(&mut w, person(), None, changes);
    let open = &w.r.machine.state.component.head.open_groups;
    assert_eq!(open.len(), calimero_app_host::MAX_OPEN_GROUPS);
    let last = format!("g{}", calimero_app_host::MAX_OPEN_GROUPS);
    assert!(w.r.machine.run_group(&last).is_none());
}

#[test]
fn a_result_method_creates_no_group() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut done = w.done("r1", &k);
    done.result.group_changes = vec![create("g1", Some(BUDGET))];
    let a = w.finish(done);
    assert!(!a.conflict, "{a:?}");
    assert!(w.r.machine.run_group("g1").is_none());
}
