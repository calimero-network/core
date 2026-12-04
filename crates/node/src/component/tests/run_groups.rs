//! How a replica applies run group changes: the creator is the entry's caller, and every rule
//! the host core checked is judged again from the entry alone.

use super::runs::{job_key, World};
use super::*;
use crate::component::budget::{Budget, Units};
use crate::component::run_groups;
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
        policy: GroupPolicy {
            max_usage,
            inputs: Vec::new(),
            max_file_bytes: 1 << 20,
            final_labels: Vec::new(),
        },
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

    let g1 = w.r.machine.run_group("g1").unwrap();
    assert_eq!((g1.principal, g1.via), (person(), None));
    assert_eq!(g1.state, GroupState::Open);
    let g2 = w.r.machine.run_group("g2").unwrap();
    assert_eq!(g2.principal, key);
    for g in ["g1", "g2"] {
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
    assert_eq!(open, ["g1", "g2"]);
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

const CAPS: RunCaps = RunCaps {
    fuel: 5,
    memory_mib: 64,
    wall_secs: 7,
};

fn link(group: &str, label: &str, index: u32) -> run_groups::GroupLink {
    run_groups::GroupLink {
        group: group.into(),
        label: label.into(),
        index,
    }
}

/// A start of `label`'s `index`-th run in `group`, under its fixed id.
fn start_in(group: &str, label: &str, index: u32) -> ComputeStart {
    let link = link(group, label, index);
    ComputeStart {
        run: run_groups::run_id(&link),
        group: Some(link),
        ..super::runs::started("ignored")
    }
}

/// A call by `caller` whose outcome starts `starts`.
fn starts_by(w: &mut World, caller: Caller, starts: Vec<ComputeStart>) {
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.caller = caller;
    c.outcome.compute_starts = starts;
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
}

fn budget_of(w: &World, group: &str) -> Budget {
    w.r.machine.run_group(group).unwrap().budget
}

fn item(w: &World, run: &str) -> Option<run_groups::GroupItem> {
    w.r.machine.state.component.tables.group_items().get(run)
}

/// A world with group `g` created by `person()` under `fuel` and a minute of wall time.
fn world_with_group(fuel: u64) -> World {
    let mut w = World::new();
    let max = Units {
        fuel,
        wall_ms: 60_000,
    };
    call_with(&mut w, person(), None, vec![create("g", Some(max))]);
    w
}

#[test]
fn each_group_run_is_granted_what_its_budget_has_left_and_holds_it() {
    let mut w = world_with_group(8);
    let starts = vec![
        start_in("g", "a", 0),
        start_in("g", "a", 1),
        start_in("g", "a", 2),
    ];
    starts_by(&mut w, person(), starts);
    assert_eq!(w.record("g.a.0").caps, CAPS);
    assert_eq!(w.record("g.a.1").caps.fuel, 3, "what was left");
    assert!(w.r.machine.run_record("g.a.2").is_none());
    assert_eq!(
        item(&w, "g.a.2").unwrap().dropped.as_deref(),
        Some(host::BUDGET_EXHAUSTED)
    );
    assert_eq!(item(&w, "g.a.0").unwrap().dropped, None);
    assert_eq!(budget_of(&w, "g").held.fuel, 8);
    assert_eq!(w.record("g.a.0").group, Some(link("g", "a", 0)));
}

#[test]
fn a_group_start_repeated_changes_nothing() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let before = (w.record("g.a.0"), budget_of(&w, "g"));
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    assert_eq!((w.record("g.a.0"), budget_of(&w, "g")), before);
}

#[test]
fn only_the_creator_and_the_groups_result_methods_start_its_runs_at_apply() {
    let mut w = world_with_group(100);
    let bob = Caller::Account {
        account: "bob".into(),
    };
    starts_by(&mut w, bob, vec![start_in("g", "a", 0)]);
    let mut wrong_id = start_in("g", "a", 1);
    wrong_id.run = "g.a.9".into();
    let mut bad_label = start_in("g", "a.b", 2);
    bad_label.run = "g.a.b.2".into();
    starts_by(
        &mut w,
        person(),
        vec![wrong_id, bad_label, start_in("nog", "a", 0)],
    );
    for run in ["g.a.0", "g.a.9", "g.a.b.2", "nog.a.0"] {
        assert!(w.r.machine.run_record(run).is_none(), "{run}");
        assert!(item(&w, run).is_none(), "{run}");
    }

    // A result method of the group's own run starts more; one of a run outside it does not.
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    w.start("plain");
    for (run, next) in [
        ("g.a.0", start_in("g", "b", 0)),
        ("plain", start_in("g", "c", 0)),
    ] {
        let k = job_key(1);
        let _a = w.assign(run, &k);
        let mut done = w.done(run, &k);
        done.result.compute_starts = vec![next];
        let a = w.finish(done);
        assert!(!a.conflict, "{a:?}");
    }
    assert!(w.r.machine.run_record("g.b.0").is_some());
    assert!(w.r.machine.run_record("g.c.0").is_none());
}

#[test]
fn a_group_run_ending_gives_back_its_grant_and_is_charged_what_it_used() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    assert_eq!(budget_of(&w, "g").held.fuel, 5);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    let done = w.done("g.a.0", &k);
    let a = w.finish(done);
    assert!(!a.conflict, "{a:?}");
    let b = budget_of(&w, "g");
    assert!(b.held.is_zero(), "{b:?}");
    assert_eq!(
        b.used,
        crate::component::budget::charged_usage(&w.record("g.a.0"))
    );
    assert!(!b.used.is_zero());
}

#[test]
fn a_retry_the_group_budget_cannot_hold_is_refused() {
    let mut w = world_with_group(5);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    let refused = w.assign("g.a.0", &k);
    assert_eq!(super::runs::why(&refused), host::BUDGET_EXHAUSTED);
    assert_eq!(w.record("g.a.0").attempts.len(), 1);
    assert_eq!(budget_of(&w, "g").held.fuel, 5);
}

#[test]
fn a_group_run_executes_the_compute_component_its_group_pinned() {
    let mut w = world_with_group(100);
    let pinned = w.r.machine.run_group("g").unwrap().compute_bundle;
    w.r.machine.state.component.head.compute_bundle = Some("later".into());
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    assert_eq!(w.record("g.a.0").compute_bundle, pinned);
    assert_ne!(pinned.as_deref(), Some("later"));
}

#[test]
fn only_a_labels_next_index_starts_and_a_dropped_start_still_takes_its_index() {
    let mut w = world_with_group(5);
    starts_by(
        &mut w,
        person(),
        vec![start_in("g", "a", 0), start_in("g", "a", 1)],
    );
    assert!(w.r.machine.run_record("g.a.0").is_some());
    assert_eq!(
        item(&w, "g.a.1").unwrap().dropped.as_deref(),
        Some(host::BUDGET_EXHAUSTED)
    );
    // A gap, and the taken index 1 again, change nothing.
    starts_by(
        &mut w,
        person(),
        vec![start_in("g", "a", 3), start_in("g", "a", 1)],
    );
    assert!(item(&w, "g.a.3").is_none());
    assert_eq!(
        item(&w, "g.a.1").unwrap().dropped.as_deref(),
        Some(host::BUDGET_EXHAUSTED)
    );
    let next = w.r.machine.run_group("g").unwrap().next;
    assert_eq!(next.get("a"), Some(&2));
}

#[test]
fn a_new_label_past_the_groups_label_limit_starts_nothing_at_apply() {
    let mut w = world_with_group(1_000_000);
    let starts: Vec<ComputeStart> = (0..=host::MAX_GROUP_LABELS)
        .map(|i| start_in("g", &format!("l{i}"), 0))
        .collect();
    // Past the app's active runs a start is dropped, which still takes its label.
    for chunk in starts.chunks(host::MAX_STARTS_PER_RUN) {
        starts_by(&mut w, person(), chunk.to_vec());
    }
    let next = w.r.machine.run_group("g").unwrap().next;
    assert_eq!(next.len(), host::MAX_GROUP_LABELS);
    let last = format!("l{}", host::MAX_GROUP_LABELS);
    assert!(!next.contains_key(&last));
    assert_eq!(
        item(&w, &format!("g.{last}.0")).unwrap().dropped.as_deref(),
        Some(host::TOO_MANY_LABELS)
    );
}

/// A start of `group`'s `label` at `index` from a call by `person()` through `via`.
fn start_through(w: &mut World, via: Option<&str>, start: ComputeStart) {
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.caller = person();
    c.via = via.map(str::to_owned);
    c.outcome.compute_starts = vec![start];
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
}

#[test]
fn a_timer_starts_runs_in_a_group_and_a_call_must_come_the_way_its_creator_came() {
    let mut w = world_with_group(100);
    let slot = 1_000 * (w.last + 1);
    let ComponentCmd::Tick(mut t) =
        crate::component::decode_entry(&super::tick(w.last, slot, Status::Ok, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    t.outcome.compute_starts = vec![start_in("g", "t", 0)];
    let a = w.push(&ComponentCmd::Tick(t));
    assert!(!a.conflict, "{a:?}");
    assert!(w.r.machine.run_record("g.t.0").is_some(), "a timer's start");

    start_through(&mut w, Some("other"), start_in("g", "v", 0));
    assert!(
        item(&w, "g.v.0").is_none(),
        "through another app than its creator's"
    );
    start_through(&mut w, None, start_in("g", "v", 0));
    assert!(
        w.r.machine.run_record("g.v.0").is_some(),
        "its creator's own"
    );
}

#[test]
fn init_and_an_upgrade_act_on_no_group() {
    let w = world_with_group(100);
    let g = w.r.machine.run_group("g").unwrap();
    assert!(!run_groups::Acting::INSTALL.may_act_on(&g));
    assert!(run_groups::Acting::TIMER.may_act_on(&g));
}

#[test]
fn two_new_labels_at_the_label_limit_drop_the_second_without_reusing_its_id() {
    let mut w = world_with_group(5);
    let fill: Vec<ComputeStart> = (1..host::MAX_GROUP_LABELS)
        .map(|i| start_in("g", &format!("l{i}"), 0))
        .collect();
    starts_by(&mut w, person(), fill);
    assert_eq!(
        w.r.machine.run_group("g").unwrap().next.len(),
        host::MAX_GROUP_LABELS - 1
    );
    starts_by(
        &mut w,
        person(),
        vec![start_in("g", "x", 0), start_in("g", "y", 0)],
    );
    let g = w.r.machine.run_group("g").unwrap();
    assert_eq!(g.next.len(), host::MAX_GROUP_LABELS);
    assert!(g.next.contains_key("x") && !g.next.contains_key("y"));
    assert_eq!(
        item(&w, "g.y.0").unwrap().dropped.as_deref(),
        Some(host::TOO_MANY_LABELS)
    );
}

#[test]
fn a_start_past_the_group_run_limit_is_dropped_and_takes_no_index() {
    let mut w = world_with_group(5);
    let limit = u32::try_from(host::MAX_GROUP_RUNS).unwrap();
    let all: Vec<ComputeStart> = (0..limit).map(|i| start_in("g", "a", i)).collect();
    starts_by(&mut w, person(), all);
    starts_by(&mut w, person(), vec![start_in("g", "a", limit)]);
    let g = w.r.machine.run_group("g").unwrap();
    assert_eq!(g.next["a"], limit);
    let over = format!("g.a.{limit}");
    assert_eq!(
        item(&w, &over).unwrap().dropped.as_deref(),
        Some(host::TOO_MANY_GROUP_RUNS)
    );
    assert!(w.r.machine.run_record(&over).is_none());
}

/// A final the leader logs for `run`: no report, outputs or usage.
fn leader_final(w: &World, run: &str, outcome: FinalOutcome) -> FinalEntry {
    FinalEntry {
        outcome,
        report: None,
        signature: None,
        outputs: Vec::new(),
        usage: crate::job_wire::ReportUsage::default(),
        ..w.done(run, &job_key(1))
    }
}

#[test]
fn a_group_run_that_ends_cancelled_timed_out_or_lost_gives_back_its_grants() {
    let lost = FinalOutcome::Failed {
        reason: FailedReason::Lost,
    };
    let timeout = FinalOutcome::Failed {
        reason: FailedReason::Timeout,
    };
    for outcome in [FinalOutcome::Cancelled, timeout, lost] {
        let mut w = world_with_group(100);
        starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
        let k = job_key(1);
        let attempts = if outcome == lost { MAX_ATTEMPTS } else { 1 };
        for _ in 0..attempts {
            let a = w.assign("g.a.0", &k);
            assert!(!a.conflict, "{a:?}");
        }
        if outcome == FinalOutcome::Cancelled {
            cancels_by(&mut w, person(), "g.a.0");
        }
        let a = w.finish(leader_final(&w, "g.a.0", outcome));
        assert!(!a.conflict, "{outcome:?}: {a:?}");
        assert!(!w.record("g.a.0").state.is_active(), "{outcome:?}");
        let b = budget_of(&w, "g");
        assert!(b.held.is_zero(), "{outcome:?}: {b:?}");
        assert_eq!(
            b.used,
            crate::component::budget::charged_usage(&w.record("g.a.0")),
            "{outcome:?}"
        );
    }
}

#[test]
fn a_result_method_sees_its_own_run_settled_in_the_group_budget() {
    let mut w = world_with_group(5);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    let mut done = w.done("g.a.0", &k);
    done.usage.fuel = 1;
    let mut ended = w.record("g.a.0");
    ended.final_ = Some(crate::component::Final {
        attempt: done.attempt,
        outcome: done.outcome,
        outputs: Vec::new(),
        usage: done.usage,
        ts_ms: done.ts_ms,
        id_term: done.id_term,
        id_seq: done.id_seq,
        message: String::new(),
        reported: done.report.is_some(),
    });
    let mut settled = budget_of(&w, "g");
    assert!(settled.left().fuel == 0, "the run holds all of it");
    settled.settle(&ended);
    let seen =
        w.r.machine
            .runs_provider(Some(&ended))
            .group("g")
            .unwrap()
            .unwrap();
    let left = settled.left();
    assert!(left.fuel > 0, "{left:?}");
    assert_eq!(
        seen.left,
        host::Units {
            fuel: left.fuel,
            wall_ms: left.wall_ms
        }
    );
}

#[test]
fn another_attempt_is_affordable_only_while_the_group_budget_holds_its_grant() {
    for (fuel, affords) in [(5, false), (10, true)] {
        let mut w = world_with_group(fuel);
        starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
        let rec = w.record("g.a.0");
        assert_eq!(w.r.machine.affords_attempt(&rec), affords, "{fuel}");
    }
    let mut w = World::new();
    w.start("plain");
    assert!(w.r.machine.affords_attempt(&w.record("plain")));
}

/// A world whose app holds the files `n` of `ns`, made by a call.
fn world_with_files(ns: &[u8]) -> World {
    let mut w = World::new();
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.outcome.files = ns.iter().map(|n| super::runs::out(*n)).collect();
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
    uploaded_by(&mut w, ns, "ada");
    w
}

/// Records `ns` as `account`'s uploads, as its call bodies would be.
fn uploaded_by(w: &mut World, ns: &[u8], account: &str) {
    let records = std::sync::Arc::make_mut(&mut w.r.machine.state.component.blobs.records);
    for n in ns {
        let record = records.get_mut(&FileMark::fixture_id(*n)).unwrap();
        record.file.uploader = Some(account.to_owned());
    }
}

#[test]
fn a_group_declares_only_its_creators_own_uploads() {
    let mut w = world_with_files(&[1, 2]);
    uploaded_by(&mut w, &[2], "bob");
    let theirs = w.r.machine.state.component.blobs.records[&FileMark::fixture_id(2)].clone();
    assert!(theirs.file.leaves(), "bob's upload may leave the app");
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", vec![super::fid(2)])],
    );
    assert!(w.r.machine.run_group("g").is_none(), "not ada's to declare");
    let after = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(2)];
    assert!(!after.file.held, "and not locked for bob");
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", vec![super::fid(1)])],
    );
    assert!(w.r.machine.run_group("g").is_some(), "her own");
}

fn create_with_inputs(group: &str, inputs: Vec<String>) -> GroupChange {
    GroupChange::Create {
        group: group.into(),
        policy: GroupPolicy {
            max_usage: None,
            inputs,
            max_file_bytes: 1 << 20,
            final_labels: Vec::new(),
        },
    }
}

#[test]
fn a_groups_declared_inputs_are_held_and_one_its_creator_may_not_name_drops_the_create() {
    let mut w = world_with_files(&[1, 2]);
    let ids = vec![super::fid(1), super::fid(2)];
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", ids.clone())],
    );
    let g = w.r.machine.run_group("g").unwrap();
    let named: Vec<String> = g.inputs.iter().map(|i| i.id.clone()).collect();
    assert_eq!(named, [gfid(1), gfid(2)], "the group's copies");
    for n in [1, 2] {
        let copy = group_record(&w, n);
        assert!(copy.file.held, "{n}'s copy held");
        assert!(copy.refs > 0, "{n}'s copy pinned");
        let app = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(n)];
        assert!(
            !app.file.held && app.refs == 0,
            "{n} stays the app's, unheld"
        );
    }
    let unknown = vec![super::fid(1), super::fid(9)];
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g2", unknown)],
    );
    assert!(w.r.machine.run_group("g2").is_none());
}

fn input_ref(n: u8) -> crate::component::runs::RunInputRef {
    crate::component::runs::RunInputRef {
        id: super::fid(n),
        size: u64::from(n),
        sha256: format!("{n:02x}").repeat(32),
    }
}

fn ended(label: &str, index: u32, outputs: Vec<u8>) -> run_groups::GroupItem {
    run_groups::GroupItem {
        label: label.into(),
        index,
        dropped: None,
        ended: true,
        outputs: outputs.into_iter().map(input_ref).collect(),
        result: None,
    }
}

#[test]
fn positional_inputs_expand_over_a_labels_ended_prefix_in_index_order() {
    use run_groups::GroupInput::{Declared, Outputs};
    let mut w = world_with_group(100);
    let mut group = w.r.machine.run_group("g").unwrap();
    group.inputs = vec![input_ref(7), input_ref(8)];
    let _ = &mut w;
    let mut failed = ended("a", 1, Vec::new());
    failed.dropped = Some("x".into());
    let running = run_groups::GroupItem {
        ended: false,
        ..ended("a", 3, Vec::new())
    };
    let items = BTreeMap::from([
        ("g.a.0".to_owned(), ended("a", 0, vec![1, 2])),
        ("g.a.1".to_owned(), failed),
        ("g.a.2".to_owned(), ended("a", 2, vec![3])),
        ("g.a.3".to_owned(), running),
        ("g.a.4".to_owned(), ended("a", 4, vec![4])),
    ]);
    let expand = |specs: &[run_groups::GroupInput]| {
        let mut rows = 0;
        run_groups::expand_inputs(&group, specs, |id| items.get(id).cloned(), &mut rows)
            .map(|files| (files, rows))
    };
    let rows_of = |specs: &[run_groups::GroupInput]| {
        let mut rows = 0;
        let _ = run_groups::expand_inputs(&group, specs, |id| items.get(id).cloned(), &mut rows);
        rows
    };
    let ids = |r: Result<(Vec<crate::component::runs::RunInputRef>, u32), &'static str>| {
        r.map(|(v, _)| v.into_iter().map(|i| i.size).collect::<Vec<u64>>())
    };
    let outputs = |from, count| Outputs {
        label: "a".into(),
        from,
        count,
    };
    assert_eq!(
        ids(expand(&[Declared { at: 1 }, outputs(0, 3)])),
        Ok(vec![8, 1, 2, 3])
    );
    assert_eq!(ids(expand(&[outputs(2, 1)])), Ok(vec![3]));
    assert_eq!(expand(&[outputs(0, 3)]).map(|(_, rows)| rows), Ok(3));
    assert_eq!(ids(expand(&[outputs(0, 0)])), Ok(vec![]));
    assert_eq!(
        ids(expand(&[Declared { at: 2 }])),
        Err(host::INPUT_NOT_IN_GROUP)
    );
    assert_eq!(ids(expand(&[outputs(0, 4)])), Err(host::SELECTOR_NOT_READY));
    assert_eq!(
        rows_of(&[outputs(0, 4)]),
        4,
        "a refusal counts the rows it read"
    );
    assert_eq!(
        rows_of(&[outputs(0, 3), outputs(0, 3)]),
        6,
        "one counter for the whole start"
    );
    let other = Outputs {
        label: "b".into(),
        from: 0,
        count: 1,
    };
    assert_eq!(ids(expand(&[other])), Err(host::SELECTOR_NOT_READY));
}

#[test]
fn an_expansion_reads_at_most_its_item_limit_empty_items_included() {
    use run_groups::GroupInput::Outputs;
    let w = world_with_group(100);
    let group = w.r.machine.run_group("g").unwrap();
    let limit = u32::try_from(host::MAX_EXPANDED_ITEMS).unwrap();
    let items: BTreeMap<String, run_groups::GroupItem> = (0..=limit)
        .map(|i| {
            let outputs = if i == limit - 1 { vec![1] } else { Vec::new() };
            (format!("g.a.{i}"), ended("a", i, outputs))
        })
        .collect();
    let expand = |count| {
        let spec = Outputs {
            label: "a".into(),
            from: 0,
            count,
        };
        let mut rows = 0;
        run_groups::expand_inputs(&group, &[spec], |id| items.get(id).cloned(), &mut rows)
            .map(|files| (files.len(), rows))
    };
    assert_eq!(expand(1), Ok((1, limit)), "the last row inside the limit");
    assert_eq!(expand(2), Err(host::EXPANSION_TOO_LARGE));
}

#[test]
fn a_group_run_reads_what_its_inputs_expand_to_when_its_start_applies() {
    use run_groups::GroupInput::{Declared, Outputs};
    let mut w = world_with_files(&[1, 2]);
    let ids = vec![super::fid(1), super::fid(2)];
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", ids.clone())],
    );
    let mut first = start_in("g", "a", 0);
    first.group_inputs = vec![Declared { at: 1 }, Declared { at: 0 }];
    let mut bad = start_in("g", "a", 1);
    bad.group_inputs = vec![Outputs {
        label: "z".into(),
        from: 0,
        count: 1,
    }];
    starts_by(&mut w, person(), vec![first, bad]);
    let read: Vec<String> = w.record("g.a.0").inputs.into_iter().map(|i| i.id).collect();
    assert_eq!(read, [gfid(2), gfid(1)]);
    assert_eq!(
        item(&w, "g.a.1").unwrap().dropped.as_deref(),
        Some(host::SELECTOR_NOT_READY)
    );
    assert_eq!(w.r.machine.run_group("g").unwrap().next["a"], 2);
}

#[test]
fn a_crafted_starts_own_inputs_are_replaced_by_its_expansion_at_apply() {
    use run_groups::GroupInput::Declared;
    let mut w = world_with_files(&[1, 2]);
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", vec![super::fid(1)])],
    );
    let mut crafted = start_in("g", "a", 0);
    crafted.group_inputs = vec![Declared { at: 0 }];
    crafted.inputs = vec![input_ref(2)];
    starts_by(&mut w, person(), vec![crafted]);
    let read: Vec<String> = w.record("g.a.0").inputs.into_iter().map(|i| i.id).collect();
    assert_eq!(read, [gfid(1)], "never the entry's own list");
}

#[test]
fn a_plain_start_cannot_name_a_groups_held_input() {
    let mut w = world_with_files(&[1, 2]);
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", vec![super::fid(1)])],
    );
    let plain = |run: &str, id: String| ComputeStart {
        inputs: vec![crate::component::runs::RunInputRef { id, ..input_ref(1) }],
        ..super::runs::started(run)
    };
    let starts = vec![plain("held", gfid(1)), plain("own", super::fid(1))];
    starts_by(&mut w, person(), starts);
    assert!(
        w.r.machine.run_record("held").is_none(),
        "the group's copy is held"
    );
    assert!(
        w.r.machine.run_record("own").is_some(),
        "the app's file stays free"
    );
}

#[test]
fn a_group_runs_final_ends_its_item_with_its_outputs() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    assert!(!item(&w, "g.a.0").unwrap().ended);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    let done = w.done("g.a.0", &k);
    let outputs: Vec<String> = done.outputs.iter().map(|o| o.id.clone()).collect();
    let a = w.finish(done);
    assert!(!a.conflict, "{a:?}");
    let it = item(&w, "g.a.0").unwrap();
    assert!(it.ended);
    let kept: Vec<String> = it.outputs.into_iter().map(|o| o.id).collect();
    let keyed: Vec<String> = (outputs.iter())
        .map(|id| run_groups::group_file_id("g", id))
        .collect();
    assert_eq!(kept, keyed, "the group's own records of them");
}

#[test]
fn a_run_reads_at_most_its_file_count_and_the_policys_bytes_per_file_never_their_sum() {
    let one = |size| crate::component::runs::RunInputRef {
        id: super::fid(1),
        size,
        sha256: String::new(),
    };
    let wide = vec![one(1); host::MAX_GROUP_RUN_INPUTS + 1];
    assert_eq!(
        run_groups::fit_inputs(wide, 1).unwrap_err(),
        host::RUN_TOO_MANY_INPUTS
    );
    let cap = host::MAX_RUN_INPUT_BYTES;
    assert_eq!(
        run_groups::fit_inputs(vec![one(1), one(1)], cap).unwrap_err(),
        host::RUN_INPUTS_TOO_LARGE,
        "two files of the cap, however small they are"
    );
    assert_eq!(run_groups::fit_inputs(vec![one(1)], cap).unwrap().len(), 1);
    assert!(
        run_groups::fit_inputs(vec![one(cap), one(cap)], cap / 2).is_ok(),
        "sizes are never summed"
    );
}

#[test]
fn a_group_declares_at_most_its_input_limit_at_apply() {
    let mut w = world_with_files(&[1]);
    let many = vec![super::fid(1); host::MAX_GROUP_INPUTS + 1];
    call_with(&mut w, person(), None, vec![create_with_inputs("g", many)]);
    assert!(w.r.machine.run_group("g").is_none());
}

#[test]
fn the_host_sees_only_the_counts_of_the_expansion_apply_makes() {
    let mut w = world_with_files(&[1, 2]);
    let ids = vec![super::fid(1), super::fid(2)];
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", ids.clone())],
    );
    let rows =
        w.r.machine
            .runs_provider(None)
            .inputs_ready("g", &[host::GroupInput::Declared(1)])
            .unwrap();
    assert_eq!(rows, (0, None), "a declared input reads no item row");
    let missing =
        w.r.machine
            .runs_provider(None)
            .inputs_ready("g", &[host::GroupInput::Declared(2)])
            .unwrap();
    assert_eq!(missing, (0, Some(host::INPUT_NOT_IN_GROUP)));
}

/// A call by `caller` whose outcome cancels `run`.
fn cancels_by(w: &mut World, caller: Caller, run: &str) {
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.caller = caller;
    c.outcome.compute_cancels = vec![run.to_owned()];
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
}

#[test]
fn a_group_runs_args_are_never_hashed_for_the_host_and_only_its_actors_cancel_it() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let active = w.r.machine.runs_provider(None).active().unwrap();
    let listed = active.iter().find(|r| r.run == "g.a.0").unwrap();
    assert!(listed.args_sha256.is_empty(), "{listed:?}");
    assert_eq!(listed.group.as_deref(), Some("g"));
    let bob = Caller::Account {
        account: "bob".into(),
    };
    cancels_by(&mut w, bob, "g.a.0");
    assert!(!w.record("g.a.0").cancel_requested, "not bob's group");
    cancels_by(&mut w, person(), "g.a.0");
    assert!(w.record("g.a.0").cancel_requested);
}

/// Sets group `g`'s bytes per file in its record.
fn set_file_bytes(w: &World, file_bytes: u64) {
    let mut groups = w.r.machine.state.component.tables.run_groups();
    let mut g = groups.get("g").unwrap();
    g.file_bytes = file_bytes;
    let _new = groups.insert("g".into(), g);
}

#[test]
fn a_starts_outcome_is_the_same_whatever_size_its_inputs_are() {
    use run_groups::GroupInput::Outputs;
    let outcome = |sizes: [u64; 2]| {
        let mut w = world_with_files(&[1, 2]);
        let max = Units {
            fuel: 100,
            wall_ms: 60_000,
        };
        call_with(&mut w, person(), None, vec![create("g", Some(max))]);
        set_file_bytes(&w, host::MAX_RUN_INPUT_BYTES / 2);
        let mut done = ended("a", 0, vec![1, 2]);
        for (o, size) in done.outputs.iter_mut().zip(sizes) {
            o.size = size;
        }
        let _new = (w.r.machine.state.component.tables.group_items()).insert("g.a.0".into(), done);
        let mut groups = w.r.machine.state.component.tables.run_groups();
        let mut g = groups.get("g").unwrap();
        let _next = g.next.insert("a".into(), 1);
        let _new = groups.insert("g".into(), g);
        let mut start = start_in("g", "b", 0);
        start.group_inputs = vec![Outputs {
            label: "a".into(),
            from: 0,
            count: 2,
        }];
        starts_by(&mut w, person(), vec![start]);
        (
            w.r.machine.run_record("g.b.0").is_some(),
            item(&w, "g.b.0").unwrap().dropped,
        )
    };
    let small = outcome([1, 1]);
    assert_eq!(small, (true, None));
    assert_eq!(
        outcome([host::MAX_RUN_INPUT_BYTES, host::MAX_RUN_INPUT_BYTES]),
        small,
        "sizes never decide"
    );
}

#[test]
fn a_crafted_start_naming_a_declared_input_twice_is_dropped() {
    use run_groups::GroupInput::Declared;
    let mut w = world_with_files(&[1]);
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", vec![super::fid(1)])],
    );
    let mut twice = start_in("g", "a", 0);
    twice.group_inputs = vec![Declared { at: 0 }, Declared { at: 0 }];
    starts_by(&mut w, person(), vec![twice]);
    assert_eq!(
        item(&w, "g.a.0").unwrap().dropped.as_deref(),
        Some(host::RUN_DUPLICATE_INPUT)
    );
}

#[test]
fn a_create_names_a_bytes_per_file_its_declared_inputs_fit() {
    let with_cap = |cap: u64| GroupChange::Create {
        group: "g".into(),
        policy: GroupPolicy {
            max_usage: None,
            inputs: vec![super::fid(4)],
            max_file_bytes: cap,
            final_labels: Vec::new(),
        },
    };
    // File 4 holds 14 bytes.
    for (cap, created) in [
        (0, false),
        (host::MAX_RUN_INPUT_BYTES + 1, false),
        (13, false),
        (14, true),
    ] {
        let mut w = world_with_files(&[4]);
        call_with(&mut w, person(), None, vec![with_cap(cap)]);
        assert_eq!(w.r.machine.run_group("g").is_some(), created, "cap {cap}");
    }
}

#[test]
fn a_group_runs_output_past_its_bytes_per_file_ends_it_too_large() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    set_file_bytes(&w, 0);
    let refused = w.finish(w.done("g.a.0", &k));
    assert_ne!(refused.status, Status::Ok, "a done final past the cap");
    assert!(w.record("g.a.0").state.is_active());
    let too_large = FinalOutcome::Failed {
        reason: FailedReason::TooLarge,
    };
    let a = w.finish(leader_final(&w, "g.a.0", too_large));
    assert_eq!(a.status, Status::Ok, "{a:?}");
    assert_eq!(w.record("g.a.0").final_.unwrap().outcome, too_large);
}

fn with_result(label: &str, index: u32, result: &[u8]) -> run_groups::GroupItem {
    run_groups::GroupItem {
        result: Some(calimero_log::Bytes(result.to_vec())),
        ..ended(label, index, Vec::new())
    }
}

fn results(from: u32, count: u32, list: bool, pointer: &str) -> run_groups::GroupSplice {
    run_groups::GroupSplice {
        pointer: pointer.into(),
        source: run_groups::SpliceSource::Results {
            label: "a".into(),
            from,
            count,
        },
        list,
    }
}

#[test]
fn a_splice_puts_results_or_the_runs_own_input_ids_at_a_pointer_of_its_args() {
    let w = world_with_group(100);
    let group = w.r.machine.run_group("g").unwrap();
    let mut failed = ended("a", 1, Vec::new());
    failed.dropped = Some("x".into());
    let items = BTreeMap::from([
        ("g.a.0".to_owned(), with_result("a", 0, br#"{"x":1}"#)),
        ("g.a.1".to_owned(), failed),
        ("g.a.2".to_owned(), with_result("a", 2, b"2")),
        (
            "g.a.3".to_owned(),
            run_groups::GroupItem {
                ended: false,
                ..ended("a", 3, Vec::new())
            },
        ),
        ("g.a.4".to_owned(), with_result("a", 4, b"4")),
    ]);
    let inputs = vec![input_ref(7), input_ref(8)];
    let splice = |args: &[u8], splices: &[run_groups::GroupSplice]| {
        let mut rows = 0;
        let read = |id: &str| items.get(id).cloned();
        run_groups::splice_args(&group, args, splices, &inputs, read, &mut rows)
            .map(|a| serde_json::from_slice::<Value>(&a).unwrap())
    };
    let args = br#"{"prior":null,"one":null,"ids":null}"#;
    let ids = run_groups::GroupSplice {
        pointer: "/ids".into(),
        source: run_groups::SpliceSource::Inputs { from: 0, count: 2 },
        list: true,
    };
    let spliced = splice(
        args,
        &[
            results(0, 2, true, "/prior"),
            results(1, 1, false, "/one"),
            ids,
        ],
    )
    .unwrap();
    assert_eq!(
        spliced,
        serde_json::json!({ "prior": [{ "x": 1 }, 2], "one": 2, "ids": [super::fid(7), super::fid(8)] })
    );
    assert_eq!(
        splice(args, &[]).unwrap(),
        serde_json::from_slice::<Value>(args).unwrap()
    );
    for (splices, code) in [
        (
            vec![results(0, 3, true, "/prior")],
            host::SELECTOR_NOT_READY,
        ),
        (vec![results(0, 2, false, "/prior")], host::BAD_SPLICE),
        (vec![results(0, 1, false, "/missing/x")], host::BAD_SPLICE),
        (
            vec![run_groups::GroupSplice {
                pointer: "/ids".into(),
                source: run_groups::SpliceSource::Inputs { from: 2, count: 1 },
                list: false,
            }],
            host::BAD_SPLICE,
        ),
    ] {
        assert_eq!(splice(args, &splices).unwrap_err(), code, "{splices:?}");
    }
    assert_eq!(
        splice(b"not json", &[results(0, 1, false, "/x")]).unwrap_err(),
        host::BAD_SPLICE
    );
}

#[test]
fn a_result_that_is_empty_or_not_json_splices_as_null_and_size_is_judged_by_shape_alone() {
    let w = world_with_group(100);
    let group = w.r.machine.run_group("g").unwrap();
    let spliced = |result: &[u8]| {
        let items = BTreeMap::from([("g.a.0".to_owned(), with_result("a", 0, result))]);
        let mut rows = 0;
        let read = |id: &str| items.get(id).cloned();
        let splice = [results(0, 1, false, "/x")];
        run_groups::splice_args(&group, b"{\"x\":0}", &splice, &[], read, &mut rows)
    };
    assert_eq!(spliced(b"").unwrap(), br#"{"x":null}"#);
    assert_eq!(spliced(b"{not json").unwrap(), br#"{"x":null}"#);
    assert_eq!(spliced(b"[1, 2]").unwrap(), br#"{"x":[1,2]}"#);
    // 16 results of the cap pass the args limit whatever they hold: refused by shape, alike.
    let many: Vec<_> = (0..16)
        .map(|n| results(n, 1, false, &format!("/r{n}")))
        .collect();
    let args = serde_json::to_vec(&serde_json::json!((0..16)
        .map(|n| (format!("r{n}"), 0))
        .collect::<BTreeMap<_, _>>()))
    .unwrap();
    for result in [b"1".as_slice(), b"\"big\"".as_slice()] {
        let items: BTreeMap<String, run_groups::GroupItem> = (0..16)
            .map(|n| (format!("g.a.{n}"), with_result("a", n, result)))
            .collect();
        let mut rows = 0;
        let read = |id: &str| items.get(id).cloned();
        let got = run_groups::splice_args(&group, &args, &many, &[], read, &mut rows);
        assert_eq!(got.unwrap_err(), host::RESULTS_TOO_LARGE);
    }
}

#[test]
fn the_hosts_splice_answer_is_the_same_whatever_a_result_holds() {
    let huge = format!("\"{}\"", "x".repeat(host::MAX_COMPUTE_ARGS_BYTES));
    let splice = host::GroupSplice {
        pointer: "/x".into(),
        source: host::SpliceSource::Results {
            label: "a".into(),
            from: 0,
            count: 1,
        },
        list: false,
    };
    let answers: Vec<_> = [
        b"true".to_vec(),
        b"false".to_vec(),
        Vec::new(),
        b"{not json".to_vec(),
        huge.into_bytes(),
    ]
    .into_iter()
    .map(|result| {
        let w = world_with_group(100);
        let item = with_result("a", 0, &result);
        let _new = (w.r.machine.state.component.tables.group_items()).insert("g.a.0".into(), item);
        let runs = w.r.machine.runs_provider(None);
        runs.splices_ready("g", b"{\"x\":0}", std::slice::from_ref(&splice), 0, 0)
            .unwrap()
    })
    .collect();
    assert!(answers.iter().all(|a| *a == answers[0]), "{answers:?}");
    assert_eq!(answers[0], (1, None), "one item row read");
}

#[test]
fn a_result_withheld_for_closed_origins_is_not_kept_for_splices() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    let mut done = w.done("g.a.0", &k);
    done.origins.closed = true;
    let a = w.finish(done);
    assert!(!a.conflict, "{a:?}");
    let kept = item(&w, "g.a.0").unwrap();
    assert!(kept.ended);
    assert_eq!(kept.result, None);
}

#[test]
fn a_group_runs_final_keeps_its_result_and_a_later_start_reads_it_spliced() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    let done = w.done("g.a.0", &k);
    let kept = done.report.as_ref().unwrap().result.clone();
    let a = w.finish(done);
    assert!(!a.conflict, "{a:?}");
    assert_eq!(
        item(&w, "g.a.0").unwrap().result.map(|r| r.0),
        Some(kept.clone())
    );

    let mut next = start_in("g", "b", 0);
    next.args = calimero_log::Bytes(br#"{"prior":null}"#.to_vec());
    next.splices = vec![results(0, 1, false, "/prior")];
    let mut bad = start_in("g", "b", 1);
    bad.splices = vec![results(0, 1, false, "/missing")];
    starts_by(&mut w, person(), vec![next, bad]);
    let args: Value = serde_json::from_slice(&w.record("g.b.0").args.0).unwrap();
    let prior: Value = serde_json::from_slice(&kept).unwrap_or(Value::Null);
    assert_eq!(args["prior"], prior);
    assert_eq!(
        item(&w, "g.b.1").unwrap().dropped.as_deref(),
        Some(host::BAD_SPLICE)
    );
}

#[test]
fn a_group_runs_result_past_its_cap_ends_it_too_large() {
    let mut w = world_with_group(100);
    starts_by(&mut w, person(), vec![start_in("g", "a", 0)]);
    let k = job_key(1);
    let _a = w.assign("g.a.0", &k);
    let mut done = w.done("g.a.0", &k);
    let big = format!("\"{}\"", "x".repeat(host::MAX_GROUP_RESULT_BYTES));
    done.report.as_mut().unwrap().result = big.into_bytes();
    let refused = w.finish(done);
    assert_eq!(
        refused.error,
        Value::String(crate::component::runs::OUTPUT_OVER_CAP.into()),
        "refused for its result's size, before anything else"
    );
    let too_large = FinalOutcome::Failed {
        reason: FailedReason::TooLarge,
    };
    let a = w.finish(leader_final(&w, "g.a.0", too_large));
    assert_eq!(a.status, Status::Ok, "{a:?}");
}

#[test]
fn a_kept_result_is_its_json_written_again_or_null() {
    assert_eq!(run_groups::kept_result(b" [1, 2] "), b"[1,2]");
    assert_eq!(run_groups::kept_result(b""), b"null");
    assert_eq!(run_groups::kept_result(b"{not json"), b"null");
}

#[test]
fn a_starts_outcome_is_the_same_whatever_its_spliced_results_hold() {
    let near_cap = format!("\"{}\"", "x".repeat(host::MAX_GROUP_RESULT_BYTES - 2));
    let outcomes: Vec<_> = [
        b"true".to_vec(),
        b"false".to_vec(),
        Vec::new(),
        b"{not json".to_vec(),
        near_cap.into_bytes(),
    ]
    .into_iter()
    .map(|result| {
        let mut w = world_with_group(100);
        // As written, even bytes no final keeps: apply never refuses on what they hold.
        let done = with_result("a", 0, &result);
        let _new = (w.r.machine.state.component.tables.group_items()).insert("g.a.0".into(), done);
        let mut groups = w.r.machine.state.component.tables.run_groups();
        let mut g = groups.get("g").unwrap();
        let _next = g.next.insert("a".into(), 1);
        let _new = groups.insert("g".into(), g);
        let mut start = start_in("g", "b", 0);
        start.args = calimero_log::Bytes(br#"{"x":0}"#.to_vec());
        start.splices = vec![results(0, 1, false, "/x")];
        starts_by(&mut w, person(), vec![start]);
        (
            w.r.machine.run_record("g.b.0").is_some(),
            item(&w, "g.b.0").unwrap().dropped,
        )
    })
    .collect();
    assert!(outcomes.iter().all(|o| *o == (true, None)), "{outcomes:?}");
}

fn create_with_finals(group: &str, final_labels: Vec<String>) -> GroupChange {
    GroupChange::Create {
        group: group.into(),
        policy: GroupPolicy {
            max_usage: None,
            inputs: Vec::new(),
            max_file_bytes: 1 << 20,
            final_labels,
        },
    }
}

/// The key of group `g`'s record of the file `n`.
fn gfid(n: u8) -> String {
    run_groups::group_file_id("g", &super::fid(n))
}

/// Group `g`'s own record of the file `n`.
fn group_record(w: &World, n: u8) -> crate::component::blobs::BlobRecord {
    let key = crate::component::parse_hex32(&gfid(n)).unwrap();
    w.r.machine.state.component.blobs.records[&key].clone()
}

/// The seal of group `g`'s record of the file `n` (its outputs and declared inputs).
fn group_seal(w: &World, n: u8) -> crate::component::blobs::FileSeal {
    group_record(w, n).file
}

/// Runs `label`'s next run in `g` to a done final whose one output is file 1, or `n`.
fn finish_one(w: &mut World, label: &str, index: u32) {
    starts_by(w, person(), vec![start_in("g", label, index)]);
    let run = format!("g.{label}.{index}");
    let k = job_key(1);
    let _a = w.assign(&run, &k);
    let a = w.finish(w.done(&run, &k));
    assert!(!a.conflict, "{a:?}");
}

#[test]
fn a_group_keeps_its_final_labels_and_one_past_their_limit_drops_the_create() {
    let mut w = World::new();
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_finals("g", vec!["out".into()])],
    );
    assert_eq!(w.r.machine.run_group("g").unwrap().final_labels, ["out"]);
    let many = (0..=host::MAX_FINAL_LABELS)
        .map(|i| format!("l{i}"))
        .collect();
    call_with(&mut w, person(), None, vec![create_with_finals("g2", many)]);
    assert!(w.r.machine.run_group("g2").is_none());
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_finals("g3", vec!["a.b".into()])],
    );
    assert!(w.r.machine.run_group("g3").is_none());
}

#[test]
fn a_final_labels_outputs_leave_and_every_other_labels_are_held() {
    let mut w = World::new();
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_finals("g", vec!["out".into()])],
    );
    finish_one(&mut w, "mid", 0);
    let mid = group_seal(&w, 1);
    assert!(
        mid.held && !mid.leaves(),
        "an intermediate is held: {mid:?}"
    );
    finish_one(&mut w, "out", 0);
    let out = group_seal(&w, 1);
    assert!(
        out.held && out.leaves() && out.final_refs == 1,
        "a final leaves: {out:?}"
    );
}

#[test]
fn a_group_runs_outputs_never_leave_when_its_group_record_is_gone() {
    let mut w = World::new();
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_finals("g", vec!["out".into()])],
    );
    starts_by(&mut w, person(), vec![start_in("g", "out", 0)]);
    let _gone = (w.r.machine.state.component.tables.run_groups()).remove("g");
    let k = job_key(1);
    let _a = w.assign("g.out.0", &k);
    let a = w.finish(w.done("g.out.0", &k));
    assert_eq!(
        a.error,
        Value::String(crate::component::runs::OUTPUT_OVER_CAP.into()),
        "a group that is gone allows no output"
    );
    let records = &w.r.machine.state.component.blobs.records;
    assert!(
        !records.contains_key(&FileMark::fixture_id(1)),
        "nothing leaves"
    );
}

#[test]
fn a_groups_declared_inputs_are_the_groups_too() {
    let mut w = world_with_files(&[1]);
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_inputs("g", vec![super::fid(1)])],
    );
    let declared = group_seal(&w, 1);
    assert!(declared.held && declared.grouped, "{declared:?}");
}

#[test]
fn every_output_of_a_group_run_is_the_groups_final_or_not() {
    let mut w = World::new();
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_finals("g", vec!["out".into()])],
    );
    finish_one(&mut w, "mid", 0);
    assert!(group_seal(&w, 1).grouped, "an intermediate");
    finish_one(&mut w, "out", 0);
    assert!(group_seal(&w, 1).grouped, "a final");
}

#[test]
fn a_closed_final_labels_later_outputs_are_held_and_only_its_actors_close_it() {
    let mut w = World::new();
    call_with(
        &mut w,
        person(),
        None,
        vec![create_with_finals("g", vec!["out".into()])],
    );
    let close = |label: &str| GroupChange::CloseLabel {
        group: "g".into(),
        label: label.into(),
    };
    let bob = Caller::Account {
        account: "bob".into(),
    };
    call_with(&mut w, bob, None, vec![close("out")]);
    assert!(
        w.r.machine.run_group("g").unwrap().closed_labels.is_empty(),
        "not bob's group"
    );
    call_with(&mut w, person(), None, vec![close("out")]);
    assert_eq!(w.r.machine.run_group("g").unwrap().closed_labels, ["out"]);
    finish_one(&mut w, "out", 0);
    let out = group_seal(&w, 1);
    assert!(
        out.held && !out.leaves(),
        "a closed label's output is held: {out:?}"
    );
}

/// A world whose group `g` names `out` final, under a budget.
fn world_with_final_group(files: &[u8]) -> World {
    let mut w = world_with_files(files);
    let mut create = create_with_finals("g", vec!["out".into()]);
    if let GroupChange::Create { policy, .. } = &mut create {
        policy.max_usage = Some(Units {
            fuel: 100,
            wall_ms: 60_000,
        });
    }
    call_with(&mut w, person(), None, vec![create]);
    w
}

#[test]
fn a_group_output_never_touches_an_app_file_with_the_same_bytes() {
    let mut w = world_with_final_group(&[1]);
    let app =
        |w: &World| w.r.machine.state.component.blobs.records[&FileMark::fixture_id(1)].clone();
    let before = app(&w);
    finish_one(&mut w, "mid", 0);
    finish_one(&mut w, "out", 0);
    assert_eq!(app(&w), before, "the app's file is as it was");
    assert!(before.file.leaves());
    let copy = group_seal(&w, 1);
    assert!(
        copy.held && copy.final_refs == 1,
        "the group's own record: {copy:?}"
    );
}

#[test]
fn an_app_file_made_after_a_group_output_with_the_same_bytes_is_the_apps_alone() {
    let mut w = world_with_final_group(&[]);
    finish_one(&mut w, "mid", 0);
    let ComponentCmd::Call(mut c) =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    c.outcome.files = vec![super::runs::out(1)];
    let a = w.push(&ComponentCmd::Call(c));
    assert!(!a.conflict, "{a:?}");
    let app = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(1)];
    assert!(!app.file.held && app.file.leaves(), "{app:?}");
    assert!(group_seal(&w, 1).held, "the group's stays held");
}
