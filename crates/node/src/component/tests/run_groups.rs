//! How a replica applies run group changes: the creator is the entry's caller, and every rule
//! the host core checked is judged again from the entry alone.

use super::runs::{job_key, World};
use super::*;
use crate::component::budget::Units;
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

/// A call by `caller`, through `via` when set, whose outcome carries `changes`; the caller stated
/// [`BUDGET`].
fn call_with(w: &mut World, caller: Caller, via: Option<&str>, changes: Vec<GroupChange>) {
    call_stating(w, caller, via, Some(BUDGET), changes);
}

/// As [`call_with`], with the budget the caller stated recorded as `max_usage`.
fn call_stating(
    w: &mut World,
    caller: Caller,
    via: Option<&str>,
    max_usage: Option<Units>,
    changes: Vec<GroupChange>,
) {
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.caller = caller;
    c.via = via.map(str::to_owned);
    c.max_usage = max_usage;
    c.outcome.group_changes = changes;
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
}

/// A timer tick whose outcome carries `changes`: no caller stated a budget for it.
fn tick_with(w: &mut World, changes: Vec<GroupChange>) -> Applied {
    let slot = 1_000 * (w.last + 1);
    let ComponentCmd::Tick(mut t) =
        crate::component::decode_entry(&super::tick(w.last, slot, Status::Ok, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    t.outcome.group_changes = changes;
    w.push(&ComponentCmd::Tick(t))
}

/// The most group `g`'s runs may use, if it was created.
fn max_of(w: &World, g: &str) -> Option<Units> {
    w.r.machine
        .run_group(g)
        .and_then(|g| g.budget)
        .map(|b| b.max)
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
    assert_eq!((g1.principal, g1.via), (person(), None));
    assert_eq!(g1.state, GroupState::Open);
    let g2 = w.r.machine.run_group("g2").unwrap();
    assert_eq!(g2.principal, key);
    let g3 = w.r.machine.run_group("g3").unwrap();
    assert_eq!((g3.principal, g3.via.as_deref()), (person(), Some("other")));
    for g in ["g1", "g2", "g3"] {
        assert_eq!(max_of(&w, g), Some(BUDGET), "{g}");
    }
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
fn a_policy_only_lowers_the_budget_the_caller_stated() {
    let mut w = World::new();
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
    call_with(&mut w, person(), None, vec![create("glow", Some(lower))]);
    call_with(&mut w, person(), None, vec![create("ghigh", Some(higher))]);
    call_with(&mut w, person(), None, vec![create("gmix", Some(mixed))]);
    assert_eq!(max_of(&w, "glow"), Some(lower));
    assert_eq!(max_of(&w, "ghigh"), Some(BUDGET));
    assert_eq!(
        max_of(&w, "gmix"),
        Some(Units {
            fuel: 10,
            wall_ms: BUDGET.wall_ms
        })
    );
}

#[test]
fn no_group_is_created_without_a_budget_its_caller_stated() {
    let mut w = World::new();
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
            let g = format!("g{i}{j}");
            call_stating(&mut w, caller.clone(), None, None, vec![create(&g, asked)]);
            assert!(w.r.machine.run_group(&g).is_none(), "{caller:?} {asked:?}");
        }
    }
    let zero = Units { fuel: 0, ..BUDGET };
    call_stating(&mut w, person(), None, Some(zero), vec![create("gz", None)]);
    assert!(w.r.machine.run_group("gz").is_none());
    let tick = tick_with(&mut w, vec![create("gtick", Some(BUDGET))]);
    assert!(!tick.conflict, "{tick:?}");
    assert!(w.r.machine.run_group("gtick").is_none());
    call_with(&mut w, visitor.clone(), None, vec![create("gv", None)]);
    let gv = w.r.machine.run_group("gv").unwrap();
    assert_eq!((gv.principal, max_of(&w, "gv")), (visitor, Some(BUDGET)));
}

#[test]
fn a_calls_xcalls_carry_the_budget_its_caller_stated() {
    let mut w = World::new();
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
    let sent: Vec<Option<Units>> = (0..2)
        .map(|seq| w.r.machine.outgoing(seq).unwrap().max_usage)
        .collect();
    assert_eq!(sent, [Some(BUDGET), None]);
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
    call_stating(&mut w, key, None, None, vec![create("gkey", None)]);
    call_stating(&mut w, app, None, None, vec![create("gapp", None)]);
    call_stating(
        &mut w,
        Caller::System,
        None,
        None,
        vec![create("gsys", None)],
    );
    call_stating(
        &mut w,
        person(),
        Some("other"),
        None,
        vec![create("gvia", None)],
    );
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
    assert_eq!(g1.principal, person());
    assert_eq!(max_of(&w, "g1"), Some(BUDGET));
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
