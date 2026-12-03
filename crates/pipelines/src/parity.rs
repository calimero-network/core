//! The node engine's pipeline behaviours the library now owns, ported from its component and
//! integration suites as tests against the mock node. Each test keeps the name of the one it ports.

use serde_json::json;

use crate::host::{ItemState, Units};
use crate::rows::{RunState, StepStatus};
use crate::testkit::{Sim, CAPS};

const HEAD: &str = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: p\n";
const DOCS: &str = "inputs:\n  docs: { kind: files }\n";

fn src(body: &str) -> String {
    format!("{HEAD}{DOCS}steps:\n{body}")
}

#[test]
fn a_missing_or_corrupt_item_row_flags_the_step_instead_of_shortening_it() {
    let mut sim = Sim::new();
    let run = sim
        .open(&src("  each: { method: m, forEach: inputs.docs, maxItems: 9 }\n  after: { method: m, needs: [each] }\n"), &[("docs", 3)], &[])
        .unwrap();
    let _i = sim.finish(&run, "each", 0, ItemState::Done);
    sim.deliver_all();
    let key = format!("p/bits/{run}/each/0").into_bytes();
    let _prev = sim.host.rows.insert(key, b"\x00\x01not a chunk".to_vec());
    let _i = sim.finish(&run, "each", 1, ItemState::Done);
    sim.deliver_all();
    let each = sim.step(&run, "each");
    assert_eq!(
        (each.status, each.reason.as_deref()),
        (StepStatus::Failed, Some("ITEMS_UNREADABLE"))
    );
    assert!(sim.all_flagged(&run), "its other runs are stopped");
    sim.deliver_all();
    assert_eq!(sim.step(&run, "after").status, StepStatus::UpstreamFailed);
    assert_eq!(sim.head(&run).state, RunState::Failed);
}

#[test]
fn the_allowance_is_a_count_or_a_share_of_the_items_rounded_down() {
    for (spec, docs, want) in [
        ("5%", 100, 5),
        ("5%", 39, 1),
        ("3%", 10, 0),
        ("100%", 7, 7),
        ("3", 100, 3),
        ("30", 4, 4),
    ] {
        let mut sim = Sim::new();
        let body = format!("  each: {{ method: m, forEach: inputs.docs, maxItems: 200, allowFailures: \"{spec}\" }}\n");
        let run = sim.open(&src(&body), &[("docs", docs)], &[]).unwrap();
        assert_eq!(sim.step(&run, "each").fan.allowed, want, "{spec} of {docs}");
    }
}

#[test]
fn failures_at_the_allowance_succeed_and_one_over_fails_and_stops_the_step() {
    let body = "  each: { method: m, forEach: inputs.docs, maxItems: 9, maxParallel: 2, allowFailures: 1 }\n";
    let mut at = Sim::new();
    let run = at.open(&src(body), &[("docs", 4)], &[]).unwrap();
    let _i = at.finish(&run, "each", 0, ItemState::Failed);
    while !at.host.active(&run).is_empty() {
        at.finish_all(&run);
    }
    assert_eq!(at.head(&run).state, RunState::SucceededWithFailures);
    let mut over = Sim::new();
    let run = over.open(&src(body), &[("docs", 4)], &[]).unwrap();
    let _i = over.finish(&run, "each", 0, ItemState::Failed);
    let _i = over.finish(&run, "each", 1, ItemState::Failed);
    over.deliver_all();
    let each = over.step(&run, "each");
    assert_eq!(
        (each.status, each.started),
        (StepStatus::Failed, 2),
        "no run started past the allowance"
    );
}

#[test]
fn a_cancel_between_waves_settles_the_step_that_has_no_run_left() {
    let mut sim = Sim::new();
    let body = "  a: { method: m, forEach: inputs.docs, maxItems: 9, maxParallel: 1 }\n";
    let run = sim.open(&src(body), &[("docs", 3)], &[]).unwrap();
    let _i = sim.finish(&run, "a", 0, ItemState::Done);
    sim.host.refuse.push_back(crate::host::Refusal::NoRoom);
    sim.deliver_all();
    assert!(sim.host.active(&run).is_empty());
    assert_eq!(
        sim.step(&run, "a").status,
        StepStatus::Running,
        "two runs to go"
    );
    sim.decide(|lib, host| lib.cancel(host, &run)).unwrap();
    let a = sim.step(&run, "a");
    assert_eq!(
        (a.status, a.reason.as_deref()),
        (StepStatus::Failed, Some("cancelled"))
    );
    assert_eq!(sim.head(&run).state, RunState::Cancelled);
}

#[test]
fn without_fail_fast_only_dependents_are_upstream_failed() {
    let mut sim = Sim::new();
    let body = "  a: { method: m }\n  b: { method: m, needs: [a] }\n  c: { method: m }\n";
    let run = sim.open(&src(body), &[("docs", 1)], &[]).unwrap();
    let _i = sim.finish(&run, "a", 0, ItemState::Failed);
    sim.finish_all(&run);
    assert_eq!(sim.step(&run, "b").status, StepStatus::UpstreamFailed);
    assert_eq!(sim.step(&run, "c").status, StepStatus::Succeeded);
    assert_eq!(sim.head(&run).state, RunState::Failed);
}

#[test]
fn a_step_gets_its_needs_outputs_its_params_and_its_needs_result() {
    let mut sim = Sim::new();
    let body = format!("{HEAD}{DOCS}params:\n  depth: {{ type: number, default: 2 }}\nsteps:\n  a: {{ method: m, inputs: [inputs.docs] }}\n  b: {{ method: m, inputs: [a.outputs], args: {{ depth: params.depth, prior: a.result }} }}\n");
    let run = sim.open(&body, &[("docs", 2)], &[]).unwrap();
    let a = sim.spec(&run, "a", 0);
    assert_eq!(
        a.inputs,
        [
            crate::host::Input::Declared(0),
            crate::host::Input::Declared(1)
        ]
    );
    let _i = sim
        .host
        .finish(&run, "a", 0, ItemState::Done, 3, Units::default());
    sim.deliver_all();
    let b = sim.spec(&run, "b", 0);
    let outputs = crate::host::Input::Outputs {
        label: "a".into(),
        from: 0,
        count: 3,
    };
    assert_eq!(b.inputs, [outputs]);
    assert_eq!(b.args, br#"{"depth":2,"prior":null}"#);
    let result = crate::host::Source::Results {
        label: "a".into(),
        from: 0,
        count: 1,
    };
    assert_eq!(b.splices[0].source, result);
}

#[test]
fn a_secret_param_reaches_the_job_but_not_the_view() {
    let mut sim = Sim::new();
    let body = format!("{HEAD}params:\n  token: {{ type: string, secret: true }}\nsteps:\n  a: {{ method: m, args: {{ t: params.token }} }}\n");
    let run = sim.open(&body, &[], &[("token", json!("s3cret"))]).unwrap();
    assert_eq!(sim.spec(&run, "a", 0).args, br#"{"t":"s3cret"}"#);
    let view = sim.lib.run(&sim.host, &run).unwrap().unwrap().to_string();
    assert!(!view.contains("s3cret"), "{view}");
}

#[test]
fn outputs_and_results_are_in_item_order_whatever_order_runs_finish() {
    let mut sim = Sim::new();
    let body = "  a: { method: m, forEach: inputs.docs, maxItems: 9 }\n  b: { method: m, forEach: a.outputs, maxItems: 9 }\n  c: { method: m, forEach: a.results, maxItems: 9, args: { x: item } }\n";
    let run = sim.open(&src(body), &[("docs", 3)], &[]).unwrap();
    for i in [2, 0, 1] {
        let _i = sim.finish(&run, "a", i, ItemState::Done);
    }
    sim.deliver_all();
    for i in 0..3 {
        let outputs = crate::host::Input::Outputs {
            label: "a".into(),
            from: i,
            count: 1,
        };
        assert_eq!(sim.spec(&run, "b", i).inputs, [outputs]);
        let result = crate::host::Source::Results {
            label: "a".into(),
            from: i,
            count: 1,
        };
        assert_eq!(sim.spec(&run, "c", i).splices[0].source, result);
    }
}

#[test]
fn later_waves_of_a_large_fan_out_continue_until_every_run_started() {
    let mut sim = Sim::new();
    sim.snapshots = false;
    let body = "  each: { method: m, forEach: inputs.docs, maxItems: 1000, maxParallel: 64 }\n";
    let run = sim.open(&src(body), &[("docs", 1000)], &[]).unwrap();
    while !sim.host.active(&run).is_empty() {
        sim.finish_all(&run);
    }
    let each = sim.step(&run, "each");
    assert_eq!(
        (each.started, each.finished, each.status),
        (1000, 1000, StepStatus::Succeeded)
    );
    assert_eq!(sim.host.counts.starts, 1000, "every index started once");
}

#[test]
fn a_fan_out_wider_than_its_pool_waits_in_the_step_not_the_queue() {
    let mut sim = Sim::new();
    sim.host.room_cap = Some(2);
    let body = "  each: { method: m, forEach: inputs.docs, maxItems: 9 }\n";
    let run = sim.open(&src(body), &[("docs", 7)], &[]).unwrap();
    assert_eq!(sim.host.active(&run).len(), 2);
    while !sim.host.active(&run).is_empty() {
        sim.finish_all(&run);
        assert!(sim.host.active(&run).len() <= 2);
    }
    assert_eq!(sim.head(&run).state, RunState::Succeeded);
}

#[test]
fn a_cost_cap_counts_what_finished_runs_used_not_their_worst_case() {
    let mut sim = Sim::new();
    sim.budget = Some(Units {
        fuel: CAPS.fuel * 5 / 2,
        wall_ms: 600_000,
    });
    let body = "  each: { method: m, forEach: inputs.docs, maxItems: 9, maxParallel: 2 }\n";
    let run = sim.open(&src(body), &[("docs", 4)], &[]).unwrap();
    while !sim.host.active(&run).is_empty() {
        sim.finish_all(&run);
    }
    let each = sim.step(&run, "each");
    assert_eq!(
        (each.started, each.status),
        (4, StepStatus::Succeeded),
        "four runs at worst case would pass the budget"
    );
}

#[test]
fn estimate_follows_the_input_count() {
    let mut sim = Sim::new();
    sim.publish(&format!(
        "{HEAD}{DOCS}steps:\n  each: {{ method: m, forEach: inputs.docs, maxItems: 50 }}\n"
    ));
    let runs = |n| {
        let counts = std::collections::BTreeMap::from([("docs".to_owned(), n)]);
        sim.lib.estimate(&sim.host, "p", &counts).unwrap()["steps"]["each"]["runs"].clone()
    };
    assert_eq!((runs(3), runs(80)), (json!("3"), json!("50")));
}

#[test]
fn a_step_completion_rewrites_a_record_whose_size_does_not_grow_with_the_fan_out() {
    let sizes = |docs: u32| {
        let mut sim = Sim::new();
        sim.snapshots = false;
        let body = "  each: { method: m, forEach: inputs.docs, maxItems: 5000 }\n";
        let run = sim.open(&src(body), &[("docs", docs)], &[]).unwrap();
        while !sim.host.active(&run).is_empty() {
            sim.finish_all(&run);
        }
        let row = |key: String| sim.host.rows[key.as_bytes()].len();
        let chunks = format!("p/bits/{run}/");
        let bits = sim
            .host
            .rows
            .keys()
            .filter(|k| k.starts_with(chunks.as_bytes()))
            .count();
        (
            row(format!("p/head/{run}")),
            row(format!("p/step/{run}/each")),
            bits,
        )
    };
    let (small, large) = (sizes(2), sizes(5000));
    assert!(
        large.0 <= small.0 + 16 && large.1 <= small.1 + 16,
        "{small:?} {large:?}"
    );
    assert_eq!(large.2, 2, "5,000 items take two bitmap chunks");
}
