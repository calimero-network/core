//! The compute run queue: who is granted a place on a job node, and when.

use std::collections::BTreeMap;

use crate::system::{PriceTable, NO_SUCH_ORG};
use serde_json::json;

use super::{
    OrgQuotas, PoolConfig, Quotas, Rejection, RunSlot, SystemCmd, SystemMachine, SystemState,
};
use crate::limits::MAX_JOB_SLOTS;

/// The runs [`job_node`] takes at once. These tests are about the queue's rules, so they fix
/// it rather than follow the default (`RUNS_PER_JOB_NODE`).
const SLOTS: usize = 2;

/// Apps `a1`, `a2`, `a3` of org `x`, `b1`, `b2` of org `y` and `p` (personal, owner alice).
fn machine() -> SystemMachine {
    let mut m = SystemMachine::default();
    for (id, org) in [
        ("a1", Some("x")),
        ("a2", Some("x")),
        ("a3", Some("x")),
        ("b1", Some("y")),
        ("b2", Some("y")),
        ("p", None),
    ] {
        let app = serde_json::from_value(json!({
            "appId": id, "name": id, "group": 2, "bundle": "b", "owner": "alice",
            "org": org.unwrap_or("p-alice"), "replicas": [1], "createdAt": 0
        }))
        .unwrap();
        let _prev = m.state.apps.records.insert(id.into(), app);
    }
    for org in ["x", "y"] {
        let _prev = m.state.orgs.records.insert(
            org.into(),
            serde_json::from_value(json!({
                "orgId": org, "name": org, "members": { "alice": "owner" }, "teams": {}
            }))
            .unwrap(),
        );
    }
    m
}

fn job_node(m: &mut SystemMachine, id: u64) {
    job_node_with_slots(m, id, SLOTS as u32);
}

/// Registers job node `id` and records that it reported `slots`.
fn job_node_with_slots(m: &mut SystemMachine, id: u64, slots: u32) {
    register_job_node(m, id);
    m.run(SystemCmd::SetJobNodeSlots {
        id,
        epoch: m.state.fleet.node_epoch[&id],
        slots,
    })
    .unwrap();
}

fn register_job_node(m: &mut SystemMachine, id: u64) {
    let node =
        serde_json::from_value(json!({ "id": id, "addr": format!("http://j{id}"), "role": "job" }))
            .unwrap();
    m.run_authorized(SystemCmd::RegisterNode {
        node,
        proof: serde_json::Value::Null,
    })
    .unwrap();
}

fn acquire(app: &str, run: &str, fuel: u64) -> SystemCmd {
    let payer = if app.starts_with('a') {
        "x"
    } else if app.starts_with('b') {
        "y"
    } else {
        "p-alice"
    };
    SystemCmd::AcquireRun {
        app: app.into(),
        run: run.into(),
        payer: payer.into(),
        fuel,
        memory_mib: 0,
        pool: None,
    }
}

fn acquire_mem(app: &str, run: &str, memory_mib: u32) -> SystemCmd {
    match acquire(app, run, 1) {
        SystemCmd::AcquireRun {
            app,
            run,
            payer,
            fuel,
            ..
        } => SystemCmd::AcquireRun {
            app,
            run,
            payer,
            fuel,
            memory_mib,
            pool: None,
        },
        other => other,
    }
}

fn pool_node(m: &mut SystemMachine, id: u64, pool: &str) {
    let node = serde_json::from_value(
        json!({ "id": id, "addr": format!("http://j{id}"), "role": "job", "pool": pool }),
    )
    .unwrap();
    m.run_authorized(SystemCmd::RegisterNode {
        node,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    // Roomy enough that a pool's `runsPerNode` is the cap.
    m.run(SystemCmd::SetJobNodeSlots {
        id,
        epoch: m.state.fleet.node_epoch[&id],
        slots: 8,
    })
    .unwrap();
}

fn pools(list: &[(&str, u32, u32)]) -> BTreeMap<String, PoolConfig> {
    list.iter()
        .map(|(name, runs, mem)| {
            (
                (*name).to_owned(),
                PoolConfig {
                    runs_per_node: *runs,
                    max_memory_mib: *mem,
                },
            )
        })
        .collect()
}

fn set_pools(
    m: &mut SystemMachine,
    list: &[(&str, u32, u32)],
) -> Result<serde_json::Value, Rejection> {
    m.run_authorized(SystemCmd::SetPools {
        pools: pools(list),
        proof: serde_json::Value::Null,
    })
}

/// How many runs each pool holds granted.
fn granted_by_pool(m: &SystemMachine) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for slot in m.state.compute.runs.values().flat_map(BTreeMap::values) {
        if slot.granted {
            *out.entry(slot.pool.clone()).or_default() += 1;
        }
    }
    out
}

/// The `(code, retryable)` of a refused acquire; the answer must be a refusal.
fn refusal(answer: Result<serde_json::Value, Rejection>) -> (String, bool) {
    let answer = answer.expect("a refusal is an answer, not an error");
    assert_eq!(answer["state"], json!("refused"), "{answer}");
    (
        answer["code"].as_str().unwrap().to_owned(),
        answer["retryable"].as_bool().unwrap(),
    )
}

fn release(app: &str, run: &str) -> SystemCmd {
    SystemCmd::ReleaseRun {
        app: app.into(),
        run: run.into(),
    }
}

fn granted(m: &SystemMachine) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (app, runs) in &*m.state.compute.runs {
        for (run, slot) in runs {
            if slot.granted {
                out.push((app.clone(), run.clone()));
            }
        }
    }
    out
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, r)| ((*a).to_owned(), (*r).to_owned()))
        .collect()
}

#[test]
fn defaults_are_four_runs_and_ten_times_the_fuel_ceiling_and_read_from_old_state() {
    let q = Quotas::default();
    assert_eq!(q.max_concurrent_runs_per_org, 4);
    assert_eq!(q.compute_fuel_per_org, 10 * crate::limits::MAX_COMPUTE_FUEL);
    let old: Quotas = serde_json::from_value(json!({ "maxAccounts": 7 })).unwrap();
    assert_eq!(old.max_concurrent_runs_per_org, 4);
    let shown = serde_json::to_value(&old).unwrap();
    assert_eq!(shown["maxConcurrentRunsPerOrg"], json!(4));
    assert_eq!(shown["computeFuelPerOrg"], json!(10_000_000_000_000u64));
    let old_state: SystemState = serde_json::from_value(json!({
        "nodes": {}, "apps": {}, "nextGroup": 1, "bundles": {}, "accounts": {},
        "credentials": {}, "apiKeys": {}, "refresh": {}, "revokedSessions": [],
        "sessionKeys": [], "orgs": {}, "invites": {}
    }))
    .unwrap();
    assert!(old_state.compute.runs.is_empty() && *old_state.compute.next_run_seq == 0);
}

#[test]
fn capacity_is_the_job_nodes_places_and_a_removed_node_takes_none_back() {
    let mut m = machine();
    job_node(&mut m, 5);
    for (app, run) in [("a1", "r1"), ("a1", "r2"), ("b1", "r3"), ("b1", "r4")] {
        m.run(acquire(app, run, 1)).unwrap();
    }
    assert_eq!(granted(&m).len(), SLOTS);
    job_node(&mut m, 6);
    assert_eq!(granted(&m).len(), 2 * SLOTS);
    m.run_authorized(SystemCmd::RemoveNode {
        id: 6,
        fleet_version: None,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    assert_eq!(granted(&m).len(), 2 * SLOTS, "granted runs stay");
    m.run(acquire("p", "r5", 1)).unwrap();
    m.run(release("a1", "r1")).unwrap();
    m.run(release("a1", "r2")).unwrap();
    assert_eq!(
        granted(&m).len(),
        SLOTS,
        "no new grant while over the capacity left"
    );
}

#[test]
fn a_replica_node_adds_no_capacity() {
    let mut m = machine();
    let node = serde_json::from_value(json!({ "id": 1, "addr": "http://n1" })).unwrap();
    m.run_authorized(SystemCmd::RegisterNode {
        node,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    m.run(acquire("a1", "r1", 1)).unwrap();
    assert!(granted(&m).is_empty());
}

#[test]
fn free_places_go_to_the_orgs_in_turn_not_to_the_one_with_the_oldest_backlog() {
    let mut m = machine();
    job_node(&mut m, 5);
    for run in ["r1", "r2", "r3", "r4", "r5"] {
        m.run(acquire("a1", run, 1)).unwrap();
    }
    m.run(acquire("b1", "w1", 1)).unwrap();
    m.run(acquire("b1", "w2", 1)).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a1", "r2")]));
    // Org x's backlog is older than every run of org y, yet y is served first.
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r2"), ("b1", "w1")]));
    // Then the org served longest ago: x, then y.
    m.run(release("a1", "r2")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r3"), ("b1", "w1")]));
    m.run(release("b1", "w1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r3"), ("b1", "w2")]));
}

#[test]
fn an_org_over_its_concurrency_cap_is_passed_over_not_waited_for() {
    let mut m = machine();
    m.state.fleet.quotas.max_concurrent_runs_per_org = 1;
    job_node(&mut m, 5);
    job_node(&mut m, 6);
    for (app, run) in [("a1", "r1"), ("a2", "r2"), ("b1", "r3"), ("b2", "r4")] {
        m.run(acquire(app, run, 1)).unwrap();
    }
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b1", "r3")]));
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a2", "r2"), ("b1", "r3")]));
}

#[test]
fn an_org_over_its_fuel_quota_waits_for_a_release_and_others_pass_it() {
    let mut m = machine();
    m.state.fleet.quotas.compute_fuel_per_org = 10;
    job_node(&mut m, 5);
    job_node(&mut m, 6);
    m.run(acquire("a1", "r1", 6)).unwrap();
    m.run(acquire("a1", "r2", 6)).unwrap();
    m.run(acquire("a1", "r3", 4)).unwrap();
    m.run(acquire("b1", "r4", 9)).unwrap();
    // r2 does not fit, and r3 behind it waits too; y is served.
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b1", "r4")]));
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(
        granted(&m),
        pairs(&[("a1", "r2"), ("a1", "r3"), ("b1", "r4")])
    );
}

#[test]
fn a_run_is_refused_with_a_code_for_an_unknown_app_a_foreign_payer_or_too_much_fuel() {
    let mut m = machine();
    assert_eq!(
        refusal(m.run(acquire("nobody", "r", 1))),
        ("NO_SUCH_APP".into(), false)
    );
    let foreign = m.run(SystemCmd::AcquireRun {
        app: "a1".into(),
        run: "r".into(),
        payer: "y".into(),
        fuel: 1,
        memory_mib: 0,
        pool: None,
    });
    assert_eq!(refusal(foreign), ("NOT_PAYER".into(), true));
    let heavy = m.run(acquire("a1", "r", crate::limits::MAX_COMPUTE_FUEL + 1));
    assert_eq!(refusal(heavy), ("FUEL_OVER_RUN_MAX".into(), false));
    assert!(m.state.compute.runs.is_empty() && *m.state.compute.next_run_seq == 0);
}

#[test]
fn an_accepted_acquire_answers_its_state_with_no_code() {
    let mut m = machine();
    let queued = m.run(acquire("a1", "r1", 1)).unwrap();
    assert_eq!(
        queued,
        json!({ "state": "queued", "code": null, "retryable": false })
    );
    job_node(&mut m, 5);
    let granted = m.run(acquire("a1", "r1", 1)).unwrap();
    assert_eq!(
        granted,
        json!({ "state": "granted", "code": null, "retryable": false })
    );
}

#[test]
fn acquiring_twice_answers_the_state_and_changes_nothing() {
    let mut m = machine();
    m.run(acquire("a1", "r1", 5)).unwrap();
    let before = m.state.compute.runs.clone().into_inner();
    let seq = *m.state.compute.next_run_seq;
    let again = m.run(acquire("a1", "r1", 99)).unwrap();
    assert_eq!(again["state"], json!("queued"));
    assert_eq!(
        (&*m.state.compute.runs, *m.state.compute.next_run_seq),
        (&before, seq)
    );
    job_node(&mut m, 5);
    let granted_now = m.run(acquire("a1", "r1", 99)).unwrap();
    assert_eq!(granted_now["state"], json!("granted"));
    assert_eq!(
        m.state.run_slot("a1", "r1"),
        Some(&RunSlot {
            payer: "x".into(),
            fuel: 5,
            seq: 0,
            granted: true,
            refused: false,
            pool: String::new(),
        })
    );
}

#[test]
fn releasing_frees_the_place_once_and_an_unknown_run_changes_nothing() {
    let mut m = machine();
    job_node(&mut m, 5);
    m.run(acquire("a1", "r1", 1)).unwrap();
    assert_eq!(m.run(release("a1", "r1")).unwrap()["released"], json!(true));
    assert!(
        m.state.compute.runs.is_empty(),
        "an app without runs has no entry"
    );
    assert_eq!(
        m.run(release("a1", "r1")).unwrap()["released"],
        json!(false)
    );
    assert_eq!(m.run(release("zz", "r")).unwrap()["released"], json!(false));
}

#[test]
fn raising_a_quota_grants_the_runs_it_held_back() {
    let mut m = machine();
    m.state.fleet.quotas.max_concurrent_runs_per_org = 1;
    job_node(&mut m, 5);
    m.run(acquire("a1", "r1", 1)).unwrap();
    m.run(acquire("a1", "r2", 1)).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1")]));
    m.run_authorized(SystemCmd::SetQuotas {
        proof: serde_json::Value::Null,
        quotas: Quotas {
            max_concurrent_runs_per_org: 2,
            ..Quotas::default()
        },
    })
    .unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a1", "r2")]));
}

#[test]
fn deleting_an_app_releases_its_runs_and_grants_the_next() {
    let mut m = machine();
    job_node(&mut m, 5);
    m.run(acquire("a1", "r1", 1)).unwrap();
    m.run(acquire("a1", "r2", 1)).unwrap();
    m.run(acquire("b1", "r3", 1)).unwrap();
    m.run(SystemCmd::DeleteApp {
        app_id: "a1".into(),
        actor: "alice".into(),
        members: Vec::new(),
    })
    .unwrap();
    assert_eq!(granted(&m), pairs(&[("b1", "r3")]));
    assert!(!m.state.compute.runs.contains_key("a1"));
}

#[test]
fn deleting_an_org_releases_the_runs_of_all_its_apps() {
    let mut m = machine();
    job_node(&mut m, 5);
    m.run(acquire("a1", "r1", 1)).unwrap();
    m.run(acquire("a2", "r2", 1)).unwrap();
    m.run(acquire("b1", "r3", 1)).unwrap();
    let _prev = m.state.orgs.records.insert(
        "x".into(),
        serde_json::from_value(json!({
            "orgId": "x", "name": "X", "members": { "alice": "owner" }, "teams": {}
        }))
        .unwrap(),
    );
    m.run_unproven(SystemCmd::DeleteOrg {
        org: "x".into(),
        actor: "alice".into(),
        consent: serde_json::Value::Null,
        at: 0,
    })
    .unwrap();
    assert_eq!(m.state.compute.runs.keys().collect::<Vec<_>>(), ["b1"]);
    assert_eq!(granted(&m), pairs(&[("b1", "r3")]));
}

#[test]
fn the_queue_survives_a_snapshot() {
    let mut m = machine();
    job_node(&mut m, 5);
    m.run(acquire("a1", "r1", 1)).unwrap();
    m.run(acquire("b1", "r2", 2)).unwrap();
    let mut restored = SystemMachine::default();
    restored.install(&m.snapshot_rows());
    assert_eq!(restored.state.compute.runs, *m.state.compute.runs);
    assert_eq!(restored.state.compute.next_run_seq, 2);
}

#[test]
fn a_run_released_before_cannot_be_acquired_late() {
    let mut m = machine();
    job_node(&mut m, 5);
    m.run(acquire("a1", "r1", 1)).unwrap();
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(
        refusal(m.run(acquire("a1", "r1", 1))),
        ("RELEASED".into(), false)
    );
    // A release that arrives first is remembered too.
    m.run(release("a1", "early")).unwrap();
    assert_eq!(
        refusal(m.run(acquire("a1", "early", 1))),
        ("RELEASED".into(), false)
    );
    assert!(m.state.compute.runs.is_empty());
}

#[test]
fn the_released_ring_keeps_the_newest_ids_per_app() {
    let mut m = machine();
    for i in 0..super::RELEASED_RUNS_KEPT + 1 {
        m.run(release("a1", &format!("r{i}"))).unwrap();
    }
    assert_eq!(
        m.state.compute.released_runs["a1"].len(),
        super::RELEASED_RUNS_KEPT
    );
    let evicted = m.run(acquire("a1", "r0", 1)).unwrap();
    assert_eq!(
        evicted["state"],
        json!("queued"),
        "the oldest id was evicted"
    );
    assert_eq!(refusal(m.run(acquire("a1", "r1", 1))).0, "RELEASED");
    assert!(!m.state.compute.released_runs.contains_key("a2"));
}

#[test]
fn deleting_an_app_forgets_its_released_ids() {
    let mut m = machine();
    m.run(release("a1", "r1")).unwrap();
    m.run(SystemCmd::DeleteApp {
        app_id: "a1".into(),
        actor: "alice".into(),
        members: Vec::new(),
    })
    .unwrap();
    assert!(m.state.compute.released_runs.is_empty());
}

#[test]
fn an_app_queues_at_most_the_active_run_cap() {
    let mut m = machine();
    for i in 0..crate::limits::MAX_ACTIVE_RUNS {
        m.run(acquire("a1", &format!("r{i}"), 1)).unwrap();
    }
    assert_eq!(
        refusal(m.run(acquire("a1", "one more", 1))),
        ("APP_QUEUE_FULL".into(), true)
    );
    // Another app of the org has its own.
    m.run(acquire("a2", "r", 1)).unwrap();
    // A repeated acquire of a queued run still answers.
    m.run(acquire("a1", "r0", 1)).unwrap();
    m.run(release("a1", "r0")).unwrap();
    m.run(acquire("a1", "one more", 1)).unwrap();
}

#[test]
fn a_run_whose_fuel_alone_exceeds_the_quota_is_refused_not_queued() {
    let mut m = machine();
    m.state.fleet.quotas.compute_fuel_per_org = 10;
    assert_eq!(
        refusal(m.run(acquire("a1", "r", 11))),
        ("FUEL_OVER_QUOTA".into(), false)
    );
    assert!(m.state.compute.runs.is_empty() && *m.state.compute.next_run_seq == 0);
    m.run(acquire("a1", "r", 10)).unwrap();
}

#[test]
fn lowering_the_fuel_quota_marks_the_queued_runs_it_can_never_grant_refused() {
    let mut m = machine();
    m.state.fleet.quotas.compute_fuel_per_org = 10;
    job_node(&mut m, 5);
    m.run(acquire("a1", "granted", 8)).unwrap();
    m.run(acquire("a1", "big", 8)).unwrap();
    m.run(acquire("a1", "small", 2)).unwrap();
    m.run_authorized(SystemCmd::SetQuotas {
        proof: serde_json::Value::Null,
        quotas: Quotas {
            compute_fuel_per_org: 5,
            ..Quotas::default()
        },
    })
    .unwrap();
    let slot = |run| m.state.run_slot("a1", run).unwrap().clone();
    assert!(slot("big").refused && !slot("big").granted);
    assert!(!slot("granted").refused, "a granted run keeps its place");
    assert!(!slot("small").refused);
    // The answer a repeated acquire gets is the permanent refusal.
    assert_eq!(
        refusal(m.run(acquire("a1", "big", 8))),
        ("FUEL_OVER_QUOTA".into(), false)
    );
    // A refused run does not hold a place or block the payer's next run.
    m.run(release("a1", "granted")).unwrap();
    assert!(m.state.run_slot("a1", "small").unwrap().granted);
    assert!(!m.state.run_slot("a1", "big").unwrap().granted);
}

const TWO_POOLS: [(&str, u32, u32); 2] = [("standard", 2, 4096), ("highmem", 1, 65536)];

#[test]
fn no_pools_is_the_legacy_single_pool() {
    let mut m = machine();
    job_node(&mut m, 5);
    assert_eq!(m.state.pool_for(1_000_000), Some(String::new()));
    assert_eq!(m.state.pool_capacity(""), SLOTS);
    for (app, run) in [("a1", "r1"), ("b1", "r2"), ("p", "r3")] {
        m.run(acquire_mem(app, run, 999_999)).unwrap();
    }
    assert_eq!(granted(&m).len(), SLOTS);
}

#[test]
fn a_highmem_run_waits_for_highmem_capacity() {
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    pool_node(&mut m, 6, "highmem");
    m.run(acquire_mem("a1", "r1", 8192)).unwrap();
    m.run(acquire_mem("b1", "r2", 8192)).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1")]));
    m.run(acquire_mem("b2", "r3", 1024)).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b2", "r3")]));
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("b1", "r2"), ("b2", "r3")]));
}

#[test]
fn capacity_is_counted_per_pool() {
    let mut m = machine();
    m.state.fleet.quotas.max_concurrent_runs_per_org = 100;
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    pool_node(&mut m, 6, "standard");
    pool_node(&mut m, 7, "highmem");
    for i in 0..6 {
        m.run(acquire_mem("a1", &format!("s{i}"), 1024)).unwrap();
    }
    for i in 0..2 {
        m.run(acquire_mem("a2", &format!("h{i}"), 8192)).unwrap();
    }
    assert_eq!(granted(&m).len(), 5);
    assert_eq!(
        granted_by_pool(&m),
        BTreeMap::from([("standard".to_owned(), 4), ("highmem".to_owned(), 1)])
    );
}

#[test]
fn memory_no_pool_fits_is_refused() {
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    assert_eq!(
        refusal(m.run(acquire_mem("a1", "r", 65537))),
        ("RUN_NO_POOL".into(), false)
    );
    assert!(m.state.compute.runs.is_empty());
}

fn acquire_in(app: &str, run: &str, memory_mib: u32, pool: &str) -> SystemCmd {
    match acquire_mem(app, run, memory_mib) {
        SystemCmd::AcquireRun {
            app,
            run,
            payer,
            fuel,
            memory_mib,
            ..
        } => SystemCmd::AcquireRun {
            app,
            run,
            payer,
            fuel,
            memory_mib,
            pool: Some(pool.into()),
        },
        other => other,
    }
}

fn slot_pool(m: &SystemMachine, app: &str, run: &str) -> String {
    m.state.run_slot(app, run).unwrap().pool.clone()
}

#[test]
fn a_named_pool_that_fits_takes_the_slot_even_when_a_smaller_pool_fits() {
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    pool_node(&mut m, 6, "highmem");
    m.run(acquire_mem("a1", "by-memory", 512)).unwrap();
    m.run(acquire_in("a1", "named", 512, "highmem")).unwrap();
    assert_eq!(slot_pool(&m, "a1", "by-memory"), "standard");
    assert_eq!(slot_pool(&m, "a1", "named"), "highmem");
    assert_eq!(
        m.state.dispatch_pool("a1", "named").as_deref(),
        Some("highmem")
    );
}

#[test]
fn a_named_pool_that_does_not_fit_or_does_not_exist_is_refused() {
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    let too_small = m.run(acquire_in("a1", "r1", 8192, "standard"));
    assert_eq!(refusal(too_small), ("RUN_NO_POOL".into(), false));
    let unknown = m.run(acquire_in("a1", "r2", 1, "nope"));
    assert_eq!(refusal(unknown), ("RUN_NO_POOL".into(), false));
    assert!(m.state.compute.runs.is_empty());
}

#[test]
fn a_named_pool_without_any_pools_is_refused() {
    let mut m = machine();
    let none = m.run(acquire_in("a1", "r1", 1, "standard"));
    assert_eq!(refusal(none), ("RUN_NO_POOL".into(), false));
}

#[test]
fn a_run_naming_no_pool_keeps_memory_placement() {
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    m.run(acquire_mem("a1", "small", 1024)).unwrap();
    m.run(acquire_mem("a1", "big", 8192)).unwrap();
    assert_eq!(slot_pool(&m, "a1", "small"), "standard");
    assert_eq!(slot_pool(&m, "a1", "big"), "highmem");
}

#[test]
fn an_acquire_from_before_named_pools_reads_as_it_did() {
    let old: SystemCmd = serde_json::from_value(
        json!({ "op": "acquireRun", "args": { "app": "a1", "run": "r1", "payer": "x", "fuel": 1, "memory_mib": 8192 } }),
    )
    .unwrap();
    assert!(matches!(&old, SystemCmd::AcquireRun { pool: None, .. }));
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    m.run(old).unwrap();
    assert_eq!(slot_pool(&m, "a1", "r1"), "highmem");
    let none = serde_json::to_value(acquire("a1", "r2", 1)).unwrap();
    assert!(!none.to_string().contains("pool"), "{none}");
}

#[test]
fn a_run_queued_before_pools_is_dispatched_to_the_default_pool() {
    let mut m = machine();
    m.run(acquire("a1", "r1", 1)).unwrap();
    set_pools(&mut m, &[("standard", 2, 4096)]).unwrap();
    job_node(&mut m, 5);
    assert_eq!(granted(&m), pairs(&[("a1", "r1")]));
    let pool = m.state.dispatch_pool("a1", "r1").unwrap();
    assert_eq!(pool, "standard");
    assert!(m.state.node_in_pool(&m.state.fleet.nodes[&5], &pool));
}

#[test]
fn org_quota_overrides_are_bounded() {
    let mut m = machine();
    let set = |m: &mut SystemMachine, payer: &str| {
        m.run_authorized(SystemCmd::SetOrgQuotas {
            payer: payer.into(),
            quotas: OrgQuotas {
                max_concurrent_runs: Some(1),
                ..OrgQuotas::default()
            },
            proof: serde_json::Value::Null,
        })
    };
    assert!(set(&mut m, &"p".repeat(super::MAX_PAYER_BYTES + 1)).is_err());
    for i in 0..super::MAX_ORG_QUOTAS {
        let _prev = m
            .state
            .fleet
            .org_quotas
            .insert(format!("org{i}"), OrgQuotas::default());
    }
    assert!(set(&mut m, "one-more").is_err());
    set(&mut m, "org0").unwrap();
}

#[test]
fn pools_are_bounded_in_number_and_name() {
    let mut m = machine();
    let many: Vec<(String, u32, u32)> = (0..=super::MAX_POOLS)
        .map(|i| (format!("p{i}"), 1, 1024))
        .collect();
    let many: Vec<(&str, u32, u32)> = many
        .iter()
        .map(|(n, r, mem)| (n.as_str(), *r, *mem))
        .collect();
    assert!(set_pools(&mut m, &many)
        .unwrap_err()
        .message()
        .starts_with("BAD_POOLS"));
    let long = "x".repeat(super::MAX_POOL_NAME_BYTES + 1);
    assert!(set_pools(&mut m, &[(long.as_str(), 1, 1024)])
        .unwrap_err()
        .message()
        .starts_with("BAD_POOLS"));
    assert!(set_pools(&mut m, &[("", 1, 1024)])
        .unwrap_err()
        .message()
        .starts_with("BAD_POOLS"));
    assert!(m.state.fleet.pools.is_empty());
    set_pools(&mut m, &many[..super::MAX_POOLS]).unwrap();
}

#[test]
fn a_node_in_an_unknown_pool_adds_no_capacity() {
    let mut m = machine();
    set_pools(&mut m, &[("standard", 2, 4096)]).unwrap();
    pool_node(&mut m, 5, "ghost");
    pool_node(&mut m, 6, "");
    assert_eq!(m.state.pool_capacity("ghost"), 0);
    assert_eq!(m.state.pool_capacity("standard"), 2);
    m.run(acquire_mem("a1", "r1", 1)).unwrap();
    m.run(acquire_mem("a1", "r2", 1)).unwrap();
    m.run(acquire_mem("b1", "r3", 1)).unwrap();
    assert_eq!(granted(&m).len(), 2);
    m.run_authorized(SystemCmd::RemoveNode {
        id: 6,
        fleet_version: None,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    assert_eq!(m.state.pool_capacity("standard"), 0);
}

#[test]
fn removing_a_pool_in_use_is_refused() {
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 6, "highmem");
    let err = set_pools(&mut m, &[("standard", 2, 4096)]).unwrap_err();
    assert!(err.message().starts_with("POOL_IN_USE"), "{err}");
    assert_eq!(m.state.fleet.pools, pools(&TWO_POOLS));
    // Without the node, a granted run still keeps its pool.
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    m.run(acquire_mem("a1", "r1", 1024)).unwrap();
    let err = set_pools(&mut m, &[("highmem", 1, 65536)]).unwrap_err();
    assert!(err.message().starts_with("POOL_IN_USE"), "{err}");
    m.run(release("a1", "r1")).unwrap();
    pool_node(&mut m, 7, "highmem");
    m.run_authorized(SystemCmd::RemoveNode {
        id: 5,
        fleet_version: None,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    set_pools(&mut m, &[("highmem", 1, 65536)]).unwrap();
}

#[test]
fn set_pools_twice_is_idempotent() {
    let mut m = machine();
    set_pools(&mut m, &TWO_POOLS).unwrap();
    pool_node(&mut m, 5, "standard");
    m.run(acquire_mem("a1", "r1", 1024)).unwrap();
    let before = granted(&m);
    let first = set_pools(&mut m, &TWO_POOLS).unwrap();
    let second = set_pools(&mut m, &TWO_POOLS).unwrap();
    assert_eq!(first, second);
    assert_eq!(granted(&m), before);
    assert_eq!(m.state.fleet.pools, pools(&TWO_POOLS));
}

fn set_org(m: &mut SystemMachine, payer: &str, quotas: OrgQuotas) {
    m.run_authorized(SystemCmd::SetOrgQuotas {
        payer: payer.into(),
        quotas,
        proof: serde_json::Value::Null,
    })
    .unwrap();
}

fn runs_cap(n: u32) -> OrgQuotas {
    OrgQuotas {
        max_concurrent_runs: Some(n),
        ..OrgQuotas::default()
    }
}

#[test]
fn an_org_at_its_override_waits_while_another_is_granted() {
    let mut m = machine();
    job_node(&mut m, 5);
    job_node(&mut m, 6);
    set_org(&mut m, "x", runs_cap(1));
    for (app, run) in [("a1", "r1"), ("a2", "r2"), ("b1", "r3")] {
        m.run(acquire(app, run, 1)).unwrap();
    }
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b1", "r3")]));
}

#[test]
fn raising_an_override_grants_waiting_runs() {
    let mut m = machine();
    job_node(&mut m, 5);
    set_org(&mut m, "x", runs_cap(1));
    m.run(acquire("a1", "r1", 1)).unwrap();
    m.run(acquire("a1", "r2", 1)).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1")]));
    set_org(&mut m, "x", runs_cap(2));
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a1", "r2")]));
}

#[test]
fn a_fuel_override_admits_a_bigger_run() {
    let mut m = machine();
    m.state.fleet.quotas.compute_fuel_per_org = 10;
    job_node(&mut m, 5);
    set_org(
        &mut m,
        "x",
        OrgQuotas {
            compute_fuel: Some(20),
            ..OrgQuotas::default()
        },
    );
    assert_eq!(
        refusal(m.run(acquire("b1", "r1", 15))),
        ("FUEL_OVER_QUOTA".into(), false)
    );
    m.run(acquire("a1", "r2", 15)).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r2")]));
}

#[test]
fn lowering_an_override_never_revokes_granted_runs() {
    let mut m = machine();
    job_node(&mut m, 5);
    for run in ["r1", "r2", "r3"] {
        m.run(acquire("a1", run, 1)).unwrap();
    }
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a1", "r2")]));
    set_org(&mut m, "x", runs_cap(1));
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a1", "r2")]));
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r2")]));
    m.run(release("a1", "r2")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r3")]));
}

#[test]
fn clearing_an_override_falls_back_to_the_cluster_quota() {
    let mut m = machine();
    job_node(&mut m, 5);
    set_org(&mut m, "x", runs_cap(1));
    m.run(acquire("a1", "r1", 1)).unwrap();
    m.run(acquire("a1", "r2", 1)).unwrap();
    assert_eq!(granted(&m).len(), 1);
    set_org(&mut m, "x", OrgQuotas::default());
    assert!(m.state.fleet.org_quotas.is_empty());
    assert_eq!(m.state.payer_quotas("x").0, 4);
    assert_eq!(granted(&m).len(), 2);
}

#[test]
fn org_quotas_are_decimal_strings_and_the_file_override_is_read() {
    let q = OrgQuotas {
        compute_fuel: Some(u64::MAX),
        max_file_bytes: Some(7),
        ..OrgQuotas::default()
    };
    let shown = serde_json::to_value(&q).unwrap();
    assert_eq!(
        shown,
        json!({ "computeFuel": u64::MAX.to_string(), "maxFileBytes": 7 })
    );
    assert_eq!(serde_json::from_value::<OrgQuotas>(shown).unwrap(), q);
    assert!(serde_json::from_value::<OrgQuotas>(json!({ "computeFuel": 5 })).is_err());
    let mut m = machine();
    set_org(&mut m, "x", q);
    assert_eq!(m.state.payer_quotas("x").2, 7);
    assert_eq!(
        m.state.payer_quotas("y").2,
        Quotas::default().max_file_bytes_per_org
    );
}

#[test]
fn only_an_organization_has_its_backups_left_uncompressed() {
    let mut m = machine();
    let of = |uncompressed_backups| OrgQuotas {
        uncompressed_backups,
        ..OrgQuotas::default()
    };
    let set = |m: &mut SystemMachine, payer: &str, quotas| {
        m.run_authorized(SystemCmd::SetOrgQuotas {
            payer: payer.into(),
            quotas,
            proof: serde_json::Value::Null,
        })
    };
    assert_eq!(set(&mut m, "x", of(Some(true))), Err(NO_SUCH_ORG));
    let _group = m.state.tenant_groups.insert("x".into(), 7);
    let _set = set(&mut m, "x", of(Some(true))).unwrap();
    assert_eq!(m.state.fleet.org_quotas["x"], of(Some(true)));
    assert_eq!(
        serde_json::to_value(of(Some(true))).unwrap(),
        json!({ "uncompressedBackups": true })
    );
    assert_eq!(serde_json::to_value(of(None)).unwrap(), json!({}));
}

fn price_table(version: u64) -> PriceTable {
    PriceTable {
        version,
        fuel_per_vcpu_second: 1_000_000_000,
        vcpu_second: 100,
        gib_second: 10,
        connector_gib: 1,
        storage_gib_month: 2,
        egress_gib: 3,
    }
}

fn set_prices(m: &mut SystemMachine, table: PriceTable) -> Result<serde_json::Value, Rejection> {
    m.run_authorized(SystemCmd::SetPriceTable {
        table,
        proof: serde_json::Value::Null,
    })
}

#[test]
fn a_price_table_version_must_rise_by_exactly_one() {
    let mut m = machine();
    assert!(m.state.fleet.price_table.is_none());
    for wrong in [0, 2] {
        let err = set_prices(&mut m, price_table(wrong)).unwrap_err();
        assert!(err.message().starts_with("PRICE_VERSION"), "{err}");
    }
    assert!(m.state.fleet.price_table.is_none());
    set_prices(&mut m, price_table(1)).unwrap();
    for wrong in [1, 3, 0] {
        let err = set_prices(&mut m, price_table(wrong)).unwrap_err();
        assert!(err.message().starts_with("PRICE_VERSION"), "{err}");
    }
    set_prices(&mut m, price_table(2)).unwrap();
    assert_eq!(m.state.fleet.price_table, Some(price_table(2)));
}

#[test]
fn a_zero_price_rate_is_refused_and_leaves_the_table_alone() {
    let mut m = machine();
    let zero = PriceTable {
        fuel_per_vcpu_second: 0,
        ..price_table(1)
    };
    let err = set_prices(&mut m, zero).unwrap_err();
    assert!(err.message().starts_with("BAD_PRICES"), "{err}");
    assert!(m.state.fleet.price_table.is_none());
    set_prices(&mut m, price_table(1)).unwrap();
    let err = set_prices(
        &mut m,
        PriceTable {
            fuel_per_vcpu_second: 0,
            ..price_table(2)
        },
    )
    .unwrap_err();
    assert!(err.message().starts_with("BAD_PRICES"), "{err}");
    assert_eq!(m.state.fleet.price_table, Some(price_table(1)));
}

#[test]
fn a_stored_price_table_survives_a_snapshot_and_an_old_snapshot_reads_none() {
    let mut m = machine();
    let without = m.snapshot_rows();
    let row = |rows: &[(Vec<u8>, Vec<u8>)]| {
        rows.iter()
            .find(|(k, _)| k == &crate::system::rows::Tracked::<()>::key("price_table"))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(row(&without), Some(vec![0xf6]), "none: CBOR null");
    set_prices(&mut m, price_table(1)).unwrap();
    let mut restored = SystemMachine::default();
    restored.install(&m.snapshot_rows());
    assert_eq!(restored.state.fleet.price_table, Some(price_table(1)));
    restored.install(&without);
    assert!(restored.state.fleet.price_table.is_none());
}

#[test]
fn a_waiting_run_names_why_it_waits() {
    let mut m = machine();
    m.run(acquire("a1", "r0", 1)).unwrap();
    assert_eq!(m.state.wait_reason("a1", "r0"), Some("NO_CAPACITY"));

    job_node(&mut m, 5);
    assert_eq!(m.state.wait_reason("a1", "r0"), None, "granted");
    m.run(acquire("b1", "r1", 1)).unwrap();
    m.run(acquire("a2", "r2", 1)).unwrap();
    assert_eq!(m.state.wait_reason("a2", "r2"), Some("POOL_FULL"));
    assert_eq!(m.state.wait_reason("a1", "nobody"), None, "no slot");
}

#[test]
fn a_payer_at_a_quota_waits_for_it_and_a_missing_place_is_named_first() {
    let mut m = machine();
    m.state.fleet.quotas.max_concurrent_runs_per_org = 1;
    m.state.fleet.quotas.compute_fuel_per_org = 10;
    for id in [5, 6] {
        job_node(&mut m, id);
    }
    m.run(acquire("a1", "r1", 6)).unwrap();
    m.run(acquire("a1", "r2", 1)).unwrap();
    assert_eq!(m.state.wait_reason("a1", "r2"), Some("PAYER_AT_RUN_QUOTA"));

    m.state.fleet.quotas.max_concurrent_runs_per_org = 4;
    m.run(acquire("a2", "r3", 6)).unwrap();
    assert_eq!(m.state.wait_reason("a2", "r3"), Some("PAYER_AT_FUEL_QUOTA"));

    // Every place held and the payer over its quota: the place is named, it is what frees first.
    m.run(acquire("b1", "r4", 1)).unwrap();
    m.run(acquire("b1", "r5", 1)).unwrap();
    m.run(acquire("b2", "r6", 1)).unwrap();
    assert_eq!(m.state.wait_reason("a2", "r3"), Some("POOL_FULL"));
}

#[test]
fn a_run_whose_pool_has_no_job_node_waits_for_capacity_while_another_pool_is_free() {
    let mut m = machine();
    set_pools(&mut m, &[("small", 2, 512), ("big", 2, 4096)]).unwrap();
    pool_node(&mut m, 5, "big");
    m.run(acquire_mem("a1", "r1", 256)).unwrap();
    assert_eq!(m.state.run_slot("a1", "r1").unwrap().pool, "small");
    assert_eq!(m.state.wait_reason("a1", "r1"), Some("NO_CAPACITY"));
    pool_node(&mut m, 6, "small");
    assert_eq!(m.state.wait_reason("a1", "r1"), None);
}

#[test]
fn queue_room_is_the_places_not_granted_and_what_the_payers_quotas_leave() {
    let mut m = machine();
    m.state.fleet.quotas.max_concurrent_runs_per_org = 3;
    m.state.fleet.quotas.compute_fuel_per_org = 10;
    let one = OrgQuotas {
        max_concurrent_runs: Some(1),
        ..OrgQuotas::default()
    };
    let _prev = m.state.fleet.org_quotas.insert("y".into(), one);
    job_node(&mut m, 5);
    job_node(&mut m, 6);
    m.run(acquire("b1", "r1", 1)).unwrap();
    m.run(acquire("b1", "r2", 1)).unwrap();
    m.run(acquire("a1", "r3", 2)).unwrap();
    let room = m.state.queue_room("x");
    // y's second run waits on y's own quota, so it holds no place from x.
    assert_eq!(
        room.fits(1, 0, None),
        2,
        "4 places, 2 granted; 2 of x's 3 runs left"
    );
    assert_eq!(room.fits(4, 0, None), 2, "8 fuel left");
    assert_eq!(room.fits(5, 0, None), 1);
    assert_eq!(room.fits(1, 0, Some("gpu")), 0, "no such pool");
    let mut room = room;
    room.take(1, 0, None, 1);
    assert_eq!(
        room.fits(1, 0, None),
        1,
        "a run on its way in takes a place"
    );
    m.run(acquire("a1", "r4", 9)).unwrap();
    assert!(
        !m.state.run_slot("a1", "r4").unwrap().granted,
        "over x's fuel"
    );
    let room = m.state.queue_room("x");
    assert_eq!(
        room.fits(0, 0, None),
        1,
        "x's waiting run counts against its runs"
    );
    assert_eq!(room.fits(1, 0, None), 0, "and its fuel");
}

#[test]
fn queue_room_counts_each_pool_apart_and_a_pool_with_no_job_node_has_none() {
    let mut m = machine();
    m.state.fleet.quotas.max_concurrent_runs_per_org = 100;
    set_pools(
        &mut m,
        &[
            ("standard", 2, 4096),
            ("highmem", 1, 65536),
            ("spare", 4, 2048),
        ],
    )
    .unwrap();
    pool_node(&mut m, 5, "standard");
    pool_node(&mut m, 6, "highmem");
    let mut room = m.state.queue_room("x");
    assert_eq!(
        room.fits(1, 1024, None),
        0,
        "spare fits by memory and has no job node"
    );
    assert_eq!(room.fits(1, 1024, Some("spare")), 0);
    assert_eq!(room.fits(1, 3000, None), 2, "standard");
    assert_eq!(room.fits(1, 0, Some("highmem")), 1);
    room.take(1, 3000, None, 2);
    assert_eq!(room.fits(1, 3000, None), 0);
    assert_eq!(
        room.fits(1, 0, Some("highmem")),
        1,
        "a run taken in standard leaves highmem"
    );
}

#[test]
fn export_stream_caps_are_stored_only_when_they_differ_from_the_defaults() {
    let shown = serde_json::to_value(Quotas::default()).unwrap();
    assert!(shown.get("maxExportStreamsPerNode").is_none());
    assert!(shown.get("maxRefExportStreamsPerNode").is_none());
    let q = Quotas {
        max_export_streams_per_node: 5,
        max_ref_export_streams_per_node: 2,
        ..Quotas::default()
    };
    let back: Quotas = serde_json::from_value(serde_json::to_value(&q).unwrap()).unwrap();
    assert_eq!(back, q);
    let old: Quotas = serde_json::from_value(json!({ "maxAccounts": 7 })).unwrap();
    assert_eq!(old.max_export_streams_per_node, 32);
    assert_eq!(old.max_ref_export_streams_per_node, 24);
}

#[test]
fn capacity_follows_the_slots_each_job_node_reported() {
    let mut m = machine();
    job_node_with_slots(&mut m, 5, 3);
    job_node_with_slots(&mut m, 6, 1);
    assert_eq!(m.state.pool_capacity(""), 4);
    register_job_node(&mut m, 7);
    assert_eq!(
        m.state.pool_capacity(""),
        4,
        "a node that has not reported takes none"
    );
    for (i, app) in ["a1", "a2", "a3", "b1", "b2", "p"].iter().enumerate() {
        m.run(acquire(app, &format!("r{i}"), 1)).unwrap();
    }
    assert_eq!(granted(&m).len(), 4);
}

#[test]
fn a_pool_grants_a_node_no_more_than_its_own_slots() {
    let mut m = machine();
    m.run_authorized(SystemCmd::SetPools {
        pools: BTreeMap::from([(
            "standard".to_owned(),
            PoolConfig {
                runs_per_node: 4,
                max_memory_mib: 4096,
            },
        )]),
        proof: serde_json::Value::Null,
    })
    .unwrap();
    job_node_with_slots(&mut m, 5, 1);
    job_node_with_slots(&mut m, 6, 6);
    assert_eq!(m.state.pool_capacity("standard"), 1 + 4);
}

#[test]
fn reported_slots_are_bounded_and_belong_to_the_current_registration() {
    let mut m = machine();
    register_job_node(&mut m, 5);
    let epoch = m.state.fleet.node_epoch[&5];
    let set = |m: &mut SystemMachine, epoch, slots| {
        m.run(SystemCmd::SetJobNodeSlots {
            id: 5,
            epoch,
            slots,
        })
    };
    assert!(set(&mut m, epoch, 0).is_err());
    assert!(set(&mut m, epoch, MAX_JOB_SLOTS as u32 + 1).is_err());
    assert!(set(&mut m, epoch, MAX_JOB_SLOTS as u32).is_ok());
    register_job_node(&mut m, 5);
    assert_eq!(
        m.state.pool_capacity(""),
        0,
        "a new registration reports again"
    );
    assert!(
        set(&mut m, epoch, 2).is_err(),
        "a report of the earlier registration"
    );
    assert!(m
        .run(SystemCmd::SetJobNodeSlots {
            id: 9,
            epoch: 0,
            slots: 2
        })
        .is_err());
}

#[test]
fn a_registration_or_genesis_cannot_carry_slots() {
    let mut m = machine();
    let with_slots = |id| {
        serde_json::from_value(json!({
            "id": id, "addr": format!("http://j{id}"), "role": "job", "slots": 4_294_967_295u64
        }))
        .unwrap()
    };
    let err = m
        .run_authorized(SystemCmd::RegisterNode {
            node: with_slots(5),
            proof: serde_json::Value::Null,
        })
        .unwrap_err();
    assert!(format!("{err:?}").contains("slots"), "{err:?}");
    assert_eq!(m.state.pool_capacity(""), 0);
    let mut fresh = SystemMachine::default();
    let err = fresh
        .run_authorized(SystemCmd::Genesis {
            governance: Default::default(),
            release: None,
            operator_key: None,
            nodes: vec![with_slots(1)],
        })
        .unwrap_err();
    assert!(format!("{err:?}").contains("slots"), "{err:?}");
}

#[test]
fn a_later_report_replaces_the_slots_a_node_reported_before() {
    let mut m = machine();
    job_node_with_slots(&mut m, 5, 4);
    assert_eq!(m.state.pool_capacity(""), 4);
    let epoch = m.state.fleet.node_epoch[&5];
    m.run(SystemCmd::SetJobNodeSlots {
        id: 5,
        epoch,
        slots: 1,
    })
    .unwrap();
    assert_eq!(m.state.pool_capacity(""), 1);
}

/// Instances `a1` (org x) and `b1` (org y) of deployment `d` owned by org `dev`, which
/// may hold one run; `a3` (org x) is made from a release.
fn deployment_runs(version: &str) -> SystemMachine {
    let mut m = machine();
    for id in ["a1", "b1"] {
        m.state.apps.records.get_mut(id).unwrap().deployment = Some("d".into());
    }
    let _prev = m.state.deployments.records.insert(
        "d".into(),
        serde_json::from_value(json!({
            "id": "d", "name": "labs", "owner": { "org": "dev" }, "apps": {},
            "createdBy": "alice", "createdAt": 0
        }))
        .unwrap(),
    );
    *m.state.cluster_version = Some(version.into());
    set_org(&mut m, "dev", runs_cap(1));
    job_node(&mut m, 5);
    job_node(&mut m, 6);
    m
}

fn acquire_as(app: &str, run: &str, payer: &str) -> SystemCmd {
    SystemCmd::AcquireRun {
        app: app.into(),
        run: run.into(),
        payer: payer.into(),
        fuel: 1,
        memory_mib: 0,
        pool: None,
    }
}

#[test]
fn instances_of_one_deployment_share_the_developers_run_quota() {
    let mut m = deployment_runs("1.0.2");
    m.run(acquire_as("a1", "r1", "dev")).unwrap();
    m.run(acquire_as("b1", "r2", "dev")).unwrap();
    m.run(acquire("a3", "r3", 1)).unwrap();
    // The customers' orgs have no override; the developer's one run is taken.
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a3", "r3")]));
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a3", "r3"), ("b1", "r2")]));
}

#[test]
fn a_run_of_an_instance_names_the_developer_as_its_payer() {
    let mut m = deployment_runs("1.0.2");
    assert_eq!(
        refusal(m.run(acquire_as("a1", "r", "x"))),
        ("NOT_PAYER".into(), true)
    );
    m.run(acquire_as("a1", "r", "dev")).unwrap();
}

#[test]
fn without_the_feature_a_run_counts_against_the_customer_org() {
    let mut m = deployment_runs("1.0.1");
    assert_eq!(
        refusal(m.run(acquire_as("a1", "r", "dev"))),
        ("NOT_PAYER".into(), true)
    );
    m.run(acquire_as("a1", "r1", "x")).unwrap();
    m.run(acquire_as("b1", "r2", "y")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b1", "r2")]));
}

#[test]
fn a_customer_at_its_run_cap_waits_while_another_customer_of_the_developer_runs() {
    let mut m = deployment_runs("1.0.2");
    set_org(&mut m, "dev", runs_cap(3));
    set_org(&mut m, "x", runs_cap(1));
    m.run(acquire_as("a1", "r1", "dev")).unwrap();
    m.run(acquire_as("a1", "r2", "dev")).unwrap();
    m.run(acquire_as("b1", "r3", "dev")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b1", "r3")]));
    assert_eq!(m.state.wait_reason("a1", "r2"), Some("PAYER_AT_RUN_QUOTA"));
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r2"), ("b1", "r3")]));
}

#[test]
fn a_customers_own_apps_do_not_count_against_its_cap_in_the_pool() {
    let mut m = deployment_runs("1.0.2");
    set_org(&mut m, "dev", runs_cap(3));
    set_org(&mut m, "x", runs_cap(1));
    m.run(acquire("a3", "r3", 1)).unwrap();
    m.run(acquire_as("a1", "r1", "dev")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a3", "r3")]));
}

fn replicas(m: &mut SystemMachine, n: u64) {
    for id in 1..=n {
        m.run_authorized(SystemCmd::RegisterNode {
            node: serde_json::from_value(
                json!({ "id": id, "addr": format!("http://n{id}"), "role": "replica" }),
            )
            .unwrap(),
            proof: serde_json::Value::Null,
        })
        .unwrap();
    }
}

fn log_version(
    m: &mut SystemMachine,
    version: &str,
    nodes: u64,
) -> Result<serde_json::Value, Rejection> {
    m.run_authorized(SystemCmd::SetClusterVersion {
        version: version.into(),
        nodes: (1..=nodes).map(|id| (id, version.to_owned())).collect(),
    })
}

#[test]
fn logging_the_version_counts_held_runs_against_the_developer() {
    let mut m = deployment_runs("1.0.1");
    replicas(&mut m, 4);
    m.run(acquire_as("a1", "r1", "x")).unwrap();
    m.run(acquire_as("b1", "r2", "y")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b1", "r2")]));

    let _ok = log_version(&mut m, "1.0.2", 4).unwrap();
    assert_eq!(m.state.compute.runs["a1"]["r1"].payer, "dev");
    assert_eq!(m.state.compute.runs["b1"]["r2"].payer, "dev");
    // Granted runs stay; the operator then lowers the developer's pool, which holds the next back.
    set_org(&mut m, "dev", runs_cap(1));
    m.run(acquire_as("a1", "r3", "dev")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("b1", "r2")]));
    m.run(release("a1", "r1")).unwrap();
    m.run(release("b1", "r2")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r3")]));
}

/// A version logged after the feature is on counts nothing again.
#[test]
fn a_later_version_leaves_the_counts_as_they_are() {
    let mut m = deployment_runs("1.0.1");
    replicas(&mut m, 4);
    let _ok = log_version(&mut m, "1.0.2", 4).unwrap();
    m.run(acquire_as("a1", "r1", "dev")).unwrap();
    m.state
        .compute
        .runs
        .get_mut("a1")
        .unwrap()
        .get_mut("r1")
        .unwrap()
        .payer = "marked".into();
    let _ok = log_version(&mut m, "1.0.3", 4).unwrap();
    assert_eq!(m.state.compute.runs["a1"]["r1"].payer, "marked");
}

#[test]
fn logging_the_version_counts_a_queued_run_against_the_developer_too() {
    let mut m = deployment_runs("1.0.1");
    m.state.apps.records.get_mut("a2").unwrap().deployment = Some("d".into());
    set_org(&mut m, "x", runs_cap(1));
    replicas(&mut m, 4);
    m.run(acquire_as("a1", "r1", "x")).unwrap();
    m.run(acquire_as("a2", "r2", "x")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1")]));

    // The queued run is the developer's now; x's own cap of one and the developer's override of
    // one both still hold it back.
    let _ok = log_version(&mut m, "1.0.2", 4).unwrap();
    assert_eq!(m.state.compute.runs["a2"]["r2"].payer, "dev");
    assert_eq!(granted(&m), pairs(&[("a1", "r1")]));
    set_org(&mut m, "x", runs_cap(2));
    assert_eq!(granted(&m), pairs(&[("a1", "r1")]));
    set_org(&mut m, "dev", runs_cap(2));
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a2", "r2")]));
    m.run(acquire_as("b1", "r3", "dev")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a1", "r1"), ("a2", "r2")]));
    m.run(release("a1", "r1")).unwrap();
    assert_eq!(granted(&m), pairs(&[("a2", "r2"), ("b1", "r3")]));
}

/// The version already logged is refused (`NOT_FORWARD`) before anything is counted again.
#[test]
fn logging_the_same_version_again_changes_nothing() {
    let mut m = deployment_runs("1.0.1");
    replicas(&mut m, 4);
    let _ok = log_version(&mut m, "1.0.2", 4).unwrap();
    m.run(acquire_as("a1", "r1", "dev")).unwrap();
    m.state
        .compute
        .runs
        .get_mut("a1")
        .unwrap()
        .get_mut("r1")
        .unwrap()
        .payer = "marked".into();
    assert!(log_version(&mut m, "1.0.2", 4).is_err());
    assert_eq!(m.state.compute.runs["a1"]["r1"].payer, "marked");
}
