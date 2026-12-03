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
    w.r.machine.run_group(g).map(|g| g.budget.max)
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
fn a_calls_xcalls_do_not_carry_the_budget_its_caller_stated() {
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
    for seq in 0..2 {
        let row = serde_json::to_value(w.r.machine.outgoing(seq).unwrap()).unwrap();
        assert!(row.get("maxUsage").is_none(), "{row}");
    }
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
fn a_call_creates_at_most_one_group_at_apply() {
    let mut w = World::new();
    call_with(
        &mut w,
        person(),
        None,
        vec![create("ga", None), create("gb", None)],
    );
    assert!(w.r.machine.run_group("ga").is_some());
    assert!(w.r.machine.run_group("gb").is_none());
}

fn account(n: usize) -> Caller {
    Caller::Account {
        account: format!("a{n}"),
    }
}

#[test]
fn a_creator_opens_at_most_its_own_limit_at_apply_and_the_app_at_most_its_bound() {
    let mut w = World::new();
    let per = calimero_app_host::MAX_OPEN_GROUPS_PER_CREATOR;
    for i in 0..=per {
        call_with(
            &mut w,
            person(),
            None,
            vec![create(&format!("gp{i}"), None)],
        );
    }
    assert!(w.r.machine.run_group(&format!("gp{}", per - 1)).is_some());
    assert!(
        w.r.machine.run_group(&format!("gp{per}")).is_none(),
        "past the creator's limit"
    );
    call_with(&mut w, account(0), None, vec![create("gother", None)]);
    assert!(
        w.r.machine.run_group("gother").is_some(),
        "another creator's limit is its own"
    );

    let mut w = World::new();
    let all = calimero_app_host::MAX_OPEN_GROUPS;
    for n in 0..all {
        call_with(
            &mut w,
            account(n / per),
            None,
            vec![create(&format!("g{n}"), None)],
        );
    }
    assert_eq!(w.r.machine.state.component.head.open_groups.len(), all);
    call_with(&mut w, account(all), None, vec![create("glast", None)]);
    assert!(
        w.r.machine.run_group("glast").is_none(),
        "past the app's bound"
    );
}

#[test]
fn a_group_id_with_a_dot_a_slash_or_past_its_length_is_not_created() {
    let mut w = World::new();
    let long = format!("g{}", "x".repeat(calimero_app_host::MAX_GROUP_ID_BYTES));
    for id in ["g1.2", "g/x", long.as_str()] {
        call_with(&mut w, person(), None, vec![create(id, None)]);
        assert!(w.r.machine.run_group(id).is_none(), "{id}");
    }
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

fn key_of(account: &str, key: &str) -> Caller {
    Caller::ApiKey {
        key: key.into(),
        account: account.into(),
    }
}

#[test]
fn an_accounts_keys_share_its_open_group_limit() {
    let mut w = World::new();
    let per = calimero_app_host::MAX_OPEN_GROUPS_PER_CREATOR;
    let ada = |i: usize| match i % 3 {
        0 => person(),
        1 => key_of("ada", "k1"),
        _ => key_of("ada", "k2"),
    };
    for i in 0..per {
        call_with(&mut w, ada(i), None, vec![create(&format!("ga{i}"), None)]);
    }
    call_with(
        &mut w,
        key_of("ada", "k3"),
        None,
        vec![create("gover", None)],
    );
    assert!(w.r.machine.run_group("gover").is_none(), "a fifth for ada");
    let seen =
        w.r.machine
            .runs_provider(None)
            .open_groups(&calimero_app_host::Caller::ApiKey {
                key_id: "k9".into(),
                account: "ada".into(),
            })
            .unwrap();
    assert_eq!(seen.by_creator, per, "the host counts ada's keys as ada");
}

#[test]
fn a_caller_with_no_account_creates_no_group_at_apply() {
    let mut w = World::new();
    let visitor = Caller::Visitor {
        link: "l".into(),
        key: "v".into(),
    };
    let app = Caller::App { app: "a".into() };
    for (i, caller) in [visitor, Caller::Public, app].into_iter().enumerate() {
        let g = format!("g{i}");
        call_with(&mut w, caller.clone(), None, vec![create(&g, None)]);
        assert!(w.r.machine.run_group(&g).is_none(), "{caller:?}");
    }
}

#[test]
fn a_budget_on_a_delivered_or_synchronous_xcall_entry_creates_no_group() {
    let mut w = World::new();
    for (g, delivered) in [("gd", true), ("gs", false)] {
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
        c.outcome.group_changes = vec![create(g, None)];
        let a = w.push(&ComponentCmd::Call(c));
        assert!(!a.conflict, "{a:?}");
        assert!(w.r.machine.run_group(g).is_none(), "{g}");
    }
}

#[test]
fn an_open_group_whose_record_is_missing_refuses_a_create_at_apply() {
    let mut w = World::new();
    let _new =
        w.r.machine
            .state
            .component
            .head
            .open_groups
            .insert("gghost".into());
    call_with(&mut w, person(), None, vec![create("g1", None)]);
    assert!(w.r.machine.run_group("g1").is_none());
}
