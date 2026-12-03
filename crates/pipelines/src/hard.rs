//! The hard cases a library on run groups must survive: a 10,000-item fan-out decided in O(wave),
//! leader changes and lost or repeated callbacks with no run stalled or started twice, and a
//! library upgrade mid-run.

use crate::host::{GroupState, Host, ItemState};
use crate::rows::{RunState, StepStatus, FORMAT};
use crate::testkit::{Peak, Sim};
use crate::Pipelines;

const SRC: &str = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: p\ninputs:\n  docs: { kind: files }\nsteps:\n  each: { method: m, forEach: inputs.docs, maxItems: 10000, maxParallel: 64 }\n  all: { method: m, collect: each.outputs }\noutputs: [all.outputs]\n";

/// Runs SRC over `n` files to its end, every final delivered; answers the busiest decision.
fn fan_out(n: u32) -> (Sim, String, Peak) {
    let mut sim = Sim::new();
    sim.snapshots = false;
    let run = sim.open(SRC, &[("docs", n)], &[]).unwrap();
    while !sim.host.active(&run).is_empty() {
        sim.finish_all(&run);
    }
    let peak = sim.peak;
    (sim, run, peak)
}

/// A tiny deterministic generator, so a failing interleaving replays.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

#[test]
fn a_ten_thousand_item_fan_out_decides_in_o_wave() {
    let (_, _, small) = fan_out(100);
    let (sim, run, large) = fan_out(10_000);
    assert_eq!(sim.head(&run).state, RunState::Succeeded);
    let each = sim.step(&run, "each");
    assert_eq!(
        (each.started, each.finished, each.outputs),
        (10_000, 10_000, 10_000)
    );
    assert_eq!(
        sim.host.counts.starts, 10_001,
        "every index once, and one collect"
    );
    assert_eq!(
        (large.reads, large.writes),
        (small.reads, small.writes),
        "a decision's rows do not grow with the items"
    );
    assert_eq!(large.starts, 64, "the first wave is one decision");
    let all = sim.spec(&run, "all", 0);
    let collect = crate::host::Input::Outputs {
        label: "each".into(),
        from: 0,
        count: 10_000,
    };
    assert_eq!(
        all.inputs,
        [collect],
        "a collect over 10,000 outputs is one reference"
    );
    let chunks = sim
        .host
        .rows
        .keys()
        .filter(|k| k.starts_with(format!("p/bits/{run}/each/").as_bytes()))
        .count();
    assert_eq!(chunks, 3);
}

#[test]
fn a_hundred_leader_changes_and_lost_callbacks_stall_or_double_nothing() {
    let mut sim = Sim::new();
    let n = 500;
    let run = sim
        .open(
            &SRC.replace("maxParallel: 64", "maxParallel: 16"),
            &[("docs", n)],
            &[],
        )
        .unwrap();
    let mut rng = Lcg(7);
    let (mut leader_changes, mut lost, mut repeated) = (0, 0, 0);
    for _ in 0..20_000 {
        if sim.head(&run).state != RunState::Running {
            break;
        }
        match rng.below(10) {
            0..=3 => {
                let active = sim.host.active(&run);
                if let Some((label, index)) = active
                    .get(rng.below(active.len().max(1) as u64) as usize)
                    .cloned()
                {
                    let _i = sim.finish(&run, &label, index, ItemState::Done);
                }
            }
            4 if !sim.host.outbox.is_empty() => {
                sim.lose();
                lost += 1;
            }
            5 if !sim.host.outbox.is_empty() => {
                let again = sim.host.outbox.front().cloned().unwrap();
                sim.host.outbox.push_front(again);
                repeated += 1;
            }
            6 => {
                // The leader dies before its decision commits: the outcome is dropped whole and the
                // callback with it; the next leader's tick or callback picks up from the records.
                let before = sim.host.clone();
                let _delivered = sim.deliver();
                let outbox = sim.host.outbox.clone();
                sim.host = before;
                sim.host.outbox = outbox;
                leader_changes += 1;
            }
            7 => sim.tick().unwrap(),
            _ => {
                let _delivered = sim.deliver();
            }
        }
        let each = sim.step(&run, "each");
        assert!(
            each.finished <= each.started,
            "finished {} > started {}",
            each.finished,
            each.started
        );
        assert!(sim.head(&run).lw <= sim.host.group(&run).unwrap().ended);
    }
    assert!(
        leader_changes >= 100 && lost >= 100 && repeated >= 100,
        "{leader_changes} {lost} {repeated}"
    );
    assert_eq!(sim.head(&run).state, RunState::Succeeded, "no run stalled");
    let each = sim.step(&run, "each");
    assert_eq!(
        (each.started, each.finished, each.status),
        (n, n, StepStatus::Succeeded)
    );
    assert_eq!(
        sim.host.counts.starts,
        u64::from(n) + 1,
        "no index started twice"
    );
    assert_eq!(sim.host.group(&run).unwrap().state, GroupState::Ended);
}

#[test]
fn a_library_upgrade_mid_run_continues_it_and_a_downgrade_writes_nothing() {
    let mut sim = Sim::new();
    let run = sim.open(SRC, &[("docs", 200)], &[]).unwrap();
    while sim.step(&run, "each").finished < 100 {
        sim.finish_all(&run);
    }
    let version = |sim: &Sim, key: String| {
        u16::from_be_bytes(sim.host.rows[key.as_bytes()][..2].try_into().unwrap())
    };
    assert_eq!(version(&sim, format!("p/head/{run}")), FORMAT);
    sim.lib = Pipelines::with_format("p", FORMAT + 1);
    sim.finish_all(&run);
    assert_eq!(
        version(&sim, format!("p/step/{run}/each")),
        FORMAT + 1,
        "a row is rewritten in the new format when written"
    );
    assert_eq!(
        version(&sim, format!("p/params/{run}")),
        FORMAT,
        "a row nothing wrote keeps its format"
    );
    sim.lib = Pipelines::new("p");
    let rows = sim.host.rows.clone();
    let _i = sim.finish(&run, "each", sim.host.active(&run)[0].1, ItemState::Done);
    assert!(sim.deliver());
    assert!(sim.tick().is_err());
    assert_eq!(sim.host.rows, rows, "the older library wrote nothing");
    sim.lib = Pipelines::with_format("p", FORMAT + 1);
    for _ in 0..1_000 {
        if sim.head(&run).state != RunState::Running {
            break;
        }
        sim.tick().unwrap();
        sim.finish_all(&run);
    }
    assert_eq!(sim.head(&run).state, RunState::Succeeded);
    let each = sim.step(&run, "each");
    assert_eq!((each.started, each.finished), (200, 200));
    assert_eq!(
        sim.host.counts.starts, 201,
        "no index started twice across the upgrade"
    );
}
