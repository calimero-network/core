//! The compute world on a job node's engine: what it prepares, how a run ends, and what a
//! run sees (its seed, its clock, canonical NaNs, up to 4 GiB of memory).

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;
use std::time::Instant;

use calimero_app_build::BuiltApp;
use calimero_app_engine_wasmtime::{CANCELLED, WALL_CLOCK_EXCEEDED};
use calimero_app_host::{
    Budget, Engine, InvocationKind, MemoryFiles, PrepareError, Prepared, Status, TrapKind,
};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::common::{assert_ok, assert_trap, built, guest, host, u64_at, ENTRY_TS_MS};
use crate::fixture::{
    compute_budget, compute_engine, compute_host, compute_host_of, compute_invocation,
    file_pattern, heavy, prepare_on, Fixture,
};

/// A wasm page.
const PAGE_BYTES: u64 = 64 * 1024;

/// The `compute_probe` guest on a fresh compute engine.
fn probe() -> (calimero_app_engine_wasmtime::WasmtimeEngine, Prepared) {
    let engine = compute_engine();
    let app = prepare_on(&engine, "compute_probe");
    (engine, app)
}

/// Fails unless `prepared` was refused for an import starting with `prefix`.
#[track_caller]
fn assert_forbidden<T>(prepared: Result<T, PrepareError>, prefix: &str) {
    match prepared {
        Err(PrepareError::ForbiddenImport(i)) => assert!(i.starts_with(prefix), "{i}"),
        Err(other) => panic!("expected ForbiddenImport({prefix}..), got {other:?}"),
        Ok(_) => panic!("expected ForbiddenImport({prefix}..), got a prepared component"),
    }
}

/// Fails unless `prepared` was refused for its ABI.
#[track_caller]
fn assert_bad_abi<T>(prepared: Result<T, PrepareError>) {
    match prepared {
        Err(PrepareError::BadAbi(_)) => {}
        Err(other) => panic!("expected BadAbi, got {other:?}"),
        Ok(_) => panic!("expected BadAbi, got a prepared component"),
    }
}

// --- what prepares where -------------------------------------------------------------------

/// A node reads a compute component's methods and caps without compiling it: `abi_of`
/// gives what `prepare` would, after the same checks, and compiles nothing.
#[test]
fn abi_of_reads_a_compute_components_abi_without_compiling_it() {
    let engine = compute_engine();
    let component = guest("compute_probe");
    let abi = engine.abi_of(&component).expect("abi");
    assert_eq!(engine.compiles(), 0, "read without compiling");
    let prepared = engine.prepare("probe", &component).expect("prepare");
    assert_eq!(engine.compiles(), 1);
    assert_eq!(abi, prepared.abi);

    let err = engine.abi_of(&guest("compute_runs")).unwrap_err();
    assert!(matches!(err, PrepareError::ForbiddenImport(_)), "{err:?}");
    let err = engine.abi_of(&guest("global_counter")).unwrap_err();
    assert!(
        matches!(
            err,
            PrepareError::ForbiddenImport(_) | PrepareError::BadAbi(_)
        ),
        "{err:?}"
    );
    assert_eq!(engine.compiles(), 1);
}

#[test]
fn a_compute_component_that_imports_the_runs_interface_is_refused_at_prepare() {
    assert_forbidden(
        compute_engine().prepare("starter-hash", &guest("compute_runs")),
        "calimero:app/runs",
    );
}

#[test]
fn the_compute_engine_refuses_components_that_import_state_or_http() {
    let engine = compute_engine();
    // clock_reader imports `calimero:app/context` and `wasi:http`.
    assert_forbidden(
        engine.prepare("clock_reader-hash", &guest("clock_reader")),
        "",
    );
    assert_forbidden(
        engine.prepare("view_writer-hash", &guest("view_writer")),
        "calimero:app/storage",
    );
}

#[test]
fn a_compute_component_prepares_on_the_compute_engine_and_is_refused_by_the_replica_engine() {
    let _ = probe();
    assert_forbidden(
        Fixture::new()
            .engine
            .prepare("compute_probe-hash", &guest("compute_probe")),
        "calimero:app/job",
    );
}

/// A compute component built on the earlier WIT minor names the compute world at that minor;
/// a job node of this release refuses it.
#[test]
fn a_compute_abi_naming_the_earlier_minor_is_refused() {
    let older = json!({
        "abiVersion": 1,
        "world": "calimero:app/compute@0.5.1",
        "methods": {},
    });
    let job = calimero_app_build::with_abi(&guest("compute_probe"), &older).expect("patch");
    assert_bad_abi(compute_engine().prepare("older-job-hash", &job));

    let previous = json!({
        "abiVersion": 1,
        "world": "calimero:app/compute@0.6.1",
        "methods": {},
    });
    let job = calimero_app_build::with_abi(&guest("compute_probe"), &previous).expect("patch");
    assert_bad_abi(compute_engine().prepare("previous-job-hash", &job));
}

#[test]
fn each_engine_refuses_an_abi_of_the_other_world() {
    let plain = json!({
        "abiVersion": 1,
        "methods": { "spin": { "kind": "call" } },
    });
    let compute_abi = json!({
        "abiVersion": 1,
        "world": "calimero:app/compute@0.10.0",
        "methods": {},
    });
    let job = calimero_app_build::with_abi(&guest("compute_probe"), &plain).expect("patch");
    assert_bad_abi(compute_engine().prepare("job-hash", &job));

    let app = calimero_app_build::with_abi(&guest("probe"), &compute_abi).expect("patch");
    assert_bad_abi(Fixture::new().engine.prepare("app-hash", &app));
}

// --- how a run ends ------------------------------------------------------------------------

#[test]
fn a_compute_run_past_its_fuel_is_out_of_fuel() {
    let (engine, app) = probe();
    let budget = Budget {
        fuel: 5_000_000,
        ..compute_budget()
    };
    let out = engine.invoke(&app, compute_host("spin", 1), budget);
    assert_trap(&out, TrapKind::OutOfFuel);
    assert_eq!(out.usage.fuel, 5_000_000);
}

#[test]
fn a_compute_run_past_its_wall_is_a_timeout() {
    let (engine, app) = probe();
    let budget = Budget {
        wall_clock: Duration::from_millis(300),
        ..compute_budget()
    };
    let started = Instant::now();
    let out = engine.invoke_cancellable(&app, compute_host("spin", 1), budget, Arc::default());
    assert_eq!(
        out.status,
        Status::Trap {
            kind: TrapKind::Timeout,
            detail: WALL_CLOCK_EXCEEDED.to_owned()
        }
    );
    assert_eq!(
        out.usage.fuel, budget.fuel,
        "a wall-capped run used its whole fuel"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_compute_run_past_its_memory_is_out_of_memory_and_reports_its_peak() {
    let (engine, app) = probe();
    let out = engine.invoke(&app, compute_host("bomb", 1), compute_budget());
    assert_trap(&out, TrapKind::OutOfMemory);
    let limit = 1_024 * PAGE_BYTES;
    assert!(
        out.usage.peak_memory > limit / 2 && out.usage.peak_memory <= limit,
        "{}",
        out.usage.peak_memory
    );
}

#[test]
fn a_compute_run_is_cancelled_from_another_thread() {
    let (engine, app) = probe();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let setter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    let out = engine.invoke_cancellable(&app, compute_host("spin", 1), compute_budget(), cancel);
    setter.join().unwrap();
    assert_eq!(
        out.status,
        Status::Trap {
            kind: TrapKind::Cancelled,
            detail: CANCELLED.to_owned()
        }
    );
    // Stopped by the epoch, like a wall clock: the store cannot say what it used.
    assert_eq!(out.usage.fuel, compute_budget().fuel);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

// --- what a run sees -----------------------------------------------------------------------

#[test]
fn compute_runs_with_the_same_seed_draw_the_same_bytes_and_other_seeds_differ() {
    let (engine, app) = probe();
    let draw = |seed| engine.invoke(&app, compute_host("draw", seed), compute_budget());
    let (a, b, c) = (draw(3), draw(3), draw(4));
    assert_ok(&a);
    assert_eq!(a.result.len(), 32);
    assert_eq!(a.result, b.result);
    assert_ne!(a.result, c.result);
}

#[test]
fn compute_runs_see_the_start_entry_clock() {
    let (engine, app) = probe();
    let out = engine.invoke(&app, compute_host("wall", 1), compute_budget());
    assert_ok(&out);
    assert_eq!(u64_at(&out.result, 0), ENTRY_TS_MS / 1_000);
}

#[test]
fn nans_are_canonical_and_identical_across_compute_runs() {
    let (engine, app) = probe();
    let run = || engine.invoke(&app, compute_host("nan", 1), compute_budget());
    let (a, b) = (run(), run());
    assert_ok(&a);
    assert_eq!(a.result, b.result);
    let canonical32 = 0x7fc0_0000u32.to_le_bytes();
    let canonical64 = 0x7ff8_0000_0000_0000u64.to_le_bytes();
    let want = [
        &canonical32[..],
        &canonical32,
        &canonical64,
        &canonical64,
        &canonical32,
    ]
    .concat();
    assert_eq!(a.result, want);
}

#[test]
fn a_compute_run_may_hold_more_than_a_pool_slot_and_reports_the_peak() {
    let (engine, app) = probe();
    let budget = Budget {
        memory_pages: 2_048,
        ..compute_budget()
    };
    let out = engine.invoke(&app, compute_host("bomb", 1), budget);
    assert_trap(&out, TrapKind::OutOfMemory);
    let (floor, limit) = (1_024 * PAGE_BYTES, 2_048 * PAGE_BYTES);
    assert!(
        out.usage.peak_memory > floor && out.usage.peak_memory <= limit,
        "{}",
        out.usage.peak_memory
    );
}

#[test]
fn a_compute_run_may_grow_to_four_gib() {
    let (engine, app) = probe();
    let budget = Budget {
        memory_pages: 65_536,
        ..compute_budget()
    };
    let out = engine.invoke(&app, compute_host("grow", 1), budget);
    assert_ok(&out);
    // The guest answers three page counts: before, what `memory.grow` returned, after.
    assert_ne!(u64_at(&out.result, 8), 0xffff_ffff, "memory.grow failed");
    assert_eq!(u64_at(&out.result, 16), 65_536);
    assert_eq!(out.usage.peak_memory, 65_536 * PAGE_BYTES);
}

#[test]
fn a_compute_run_reads_its_run_id_through_the_job_interface() {
    let (engine, app) = probe();
    let out = engine.invoke(&app, compute_host("id", 1), compute_budget());
    assert_ok(&out);
    assert_eq!(out.result, b"run-1");
}

// --- the cluster tests' compute fixture ----------------------------------------------------

/// The compute fixture app, built once: its app component and its compute component.
fn compute_fixture() -> &'static BuiltApp {
    static BUILT: OnceLock<BuiltApp> = OnceLock::new();
    BUILT.get_or_init(|| built("../../apps/fixture-compute"))
}

fn fixture_compute() -> &'static [u8] {
    &compute_fixture()
        .compute
        .as_ref()
        .expect("the fixture has compute methods")
        .component
}

#[test]
fn the_fixtures_compute_component_prepares_on_the_compute_engine_and_not_on_a_replica() {
    let prepared = compute_engine()
        .prepare("fixture-compute", fixture_compute())
        .expect("compute engine");
    assert!(prepared.abi.methods.contains_key("digest"));
    assert!(!prepared.abi.methods.contains_key("onDone"));

    assert_forbidden(
        Fixture::new()
            .engine
            .prepare("fixture-compute", fixture_compute()),
        "calimero:app/job",
    );
    compute_engine()
        .prepare("fixture-app", &compute_fixture().app.component)
        .err()
        .expect("a job node refuses the app component");
}

#[test]
fn a_compute_run_of_the_fixture_writes_its_input_xor_the_seeded_stream() {
    // The input: the `files` guest's 1.25 MiB pattern, kept in a store the run reads.
    let fx = Fixture::new();
    let writer = fx.prepare("files");
    let files = MemoryFiles::default();
    let call = host(InvocationKind::Call, "write", b"").with_files(Arc::new(files.clone()));
    let made = fx.engine.invoke(&writer, call, heavy());
    assert_ok(&made);
    files.apply(&made.new_files);
    let input_id = String::from_utf8(made.result).unwrap();
    let input = file_pattern();

    let seed = 9;
    let engine = compute_engine();
    let app = engine
        .prepare("fixture-compute", fixture_compute())
        .expect("prepare");
    let run = || {
        let mut inv = compute_invocation("digest", seed);
        inv.compute.as_mut().unwrap().inputs = vec![input_id.clone()];
        let host = compute_host_of(inv).with_files(Arc::new(files.clone()));
        let budget = Budget {
            wall_clock: Duration::from_secs(60),
            memory_pages: 4_096,
            ..compute_budget()
        };
        engine.invoke(&app, host, budget)
    };
    let (a, b) = (run(), run());
    assert_ok(&a);

    let mut stream = vec![0u8; input.len()];
    compute_host("digest", seed).random_fill(&mut stream);
    let expected: Vec<u8> = input.iter().zip(&stream).map(|(i, k)| i ^ k).collect();
    assert_eq!(a.new_files.len(), 1);
    assert_eq!(a.new_files[0].size, expected.len() as u64);
    assert_eq!(a.new_files[0].sha256, Sha256::digest(&expected).to_vec());
    assert_eq!(a.new_files[0], b.new_files[0]);
    let hash = hex::encode(Sha256::digest(&input));
    assert_eq!(a.result, format!("[\"{hash}\"]").into_bytes());
}
