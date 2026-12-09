//! Every way a run can exceed what it was given ends it with the matching `TrapKind`, fast.

use std::time::Duration;
use std::time::Instant;

use calimero_app_engine_wasmtime::{WasmtimeEngine, SLOT_RESERVATION_BYTES};
use calimero_app_host::{Budget, Engine, InvocationKind, Status, TrapKind, FUEL_PER_BYTE};

use crate::common::{assert_ok, assert_trap, guest, host, trap_kind, CACHE_KEY};
use crate::fixture::{heavy, wall_only, Fixture};

/// Fails unless `started` was under `limit` ago: a limit ends the run promptly.
#[track_caller]
fn assert_within(started: Instant, limit: Duration) {
    assert!(started.elapsed() < limit, "{:?}", started.elapsed());
}

#[test]
fn a_replica_engine_reserves_4_gib_per_memory_slot() {
    let fx = Fixture::new();
    assert_eq!(fx.engine.memory_reservation(), SLOT_RESERVATION_BYTES);
    assert_eq!(fx.engine.memory_reservation(), 1 << 32);
}

#[test]
fn infinite_loop_runs_out_of_fuel() {
    let fx = Fixture::new();
    let app = fx.prepare("spin");
    let started = Instant::now();
    let out = fx.call(&app, "spin", b"");
    assert_trap(&out, TrapKind::OutOfFuel);
    assert_within(started, Duration::from_secs(2));
    assert_eq!(out.usage.fuel, Budget::call().fuel);
}

#[test]
fn epoch_deadline_times_out() {
    let fx = Fixture::new();
    let app = fx.prepare("spin");
    let started = Instant::now();
    let out = fx.engine.invoke(
        &app,
        host(InvocationKind::Call, "spin", b""),
        wall_only(Duration::from_millis(200)),
    );
    assert_trap(&out, TrapKind::Timeout);
    assert_within(started, Duration::from_secs(2));
}

/// A loop stopped by the epoch reports its whole fuel budget as used: wasmtime does not write
/// the fuel a loop burns back to the store before the epoch handler traps, so the store's fuel
/// would say the loop used next to nothing (`invoke::stopped_by_epoch`).
#[test]
fn a_loop_the_epoch_stops_reports_its_whole_fuel_budget() {
    let fx = Fixture::new();
    let app = fx.prepare("spin");
    // Far more than 200 ms of spinning can burn, so only the wall clock can stop it.
    let fuel = 1_000_000_000_000;
    let budget = Budget {
        fuel,
        ..wall_only(Duration::from_millis(200))
    };
    let out = fx
        .engine
        .invoke(&app, host(InvocationKind::Call, "spin", b""), budget);
    assert_trap(&out, TrapKind::Timeout);
    assert_eq!(out.usage.fuel, fuel);

    // The same through the per-tick callback of a cancellable run.
    let cancel = std::sync::Arc::default();
    let out = fx.engine.invoke_cancellable(
        &app,
        host(InvocationKind::Call, "spin", b""),
        budget,
        cancel,
    );
    assert_trap(&out, TrapKind::Timeout);
    assert_eq!(out.usage.fuel, fuel);
}

#[test]
fn memory_bomb_is_out_of_memory() {
    let fx = Fixture::new();
    let app = fx.prepare("membomb");
    assert_trap(&fx.call(&app, "bomb", b""), TrapKind::OutOfMemory);
}

#[test]
fn deep_recursion_is_stack_overflow() {
    let fx = Fixture::new();
    let app = fx.prepare("deep");
    assert_trap(&fx.call(&app, "deep", b""), TrapKind::StackOverflow);
}

#[test]
fn an_exhausted_instance_pool_is_a_retryable_timeout() {
    let cache = tempfile::tempdir().expect("tempdir");
    let engine =
        WasmtimeEngine::with_pool_size(cache.path().to_path_buf(), &CACHE_KEY, 1).expect("engine");
    let spin = engine.prepare("spin", &guest("spin")).expect("spin");
    let counter = engine
        .prepare("gc", &guest("global_counter"))
        .expect("counter");
    let bump = || {
        engine.invoke(
            &counter,
            host(InvocationKind::Call, "bump", b""),
            Budget::call(),
        )
    };
    std::thread::scope(|scope| {
        let busy = scope.spawn(|| {
            engine.invoke(
                &spin,
                host(InvocationKind::Call, "spin", b""),
                wall_only(Duration::from_millis(1_500)),
            )
        });
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            bump().status,
            Status::Trap {
                kind: TrapKind::Unavailable,
                detail: "instance pool exhausted".to_owned(),
            }
        );
        let busy = busy.join().expect("busy thread");
        assert_eq!(trap_kind(&busy), Some(TrapKind::Timeout));
    });
    assert_eq!(bump().status, Status::Ok, "the slot is free again");
}

#[test]
fn a_store_cannot_hold_unbounded_host_resources() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    match fx.call(&app, "pollables", b"").status {
        Status::Trap {
            kind: TrapKind::HostDenied,
            detail,
        } => assert!(detail.contains("resource table"), "{detail}"),
        other => panic!("expected HostDenied, got {other:?}"),
    }
}

#[test]
fn ten_thousand_and_one_writes_trap() {
    let fx = Fixture::new();
    let app = fx.prepare("view_writer");
    let out = fx.call(&app, "write_n", &10_001u32.to_le_bytes());
    assert_trap(&out, TrapKind::HostDenied);
    assert!(out.diff.is_empty());

    let out = fx.call(&app, "write_n", &10_000u32.to_le_bytes());
    assert_ok(&out);
    assert_eq!(out.diff.len(), 10_000);
}

/// Writes past the run's 1 MiB are refused at the host call, so a guest
/// cannot pile values into host memory before the entry check.
#[test]
fn writes_past_the_run_cap_trap_host_denied_at_the_call() {
    let fx = Fixture::new();
    let app = fx.prepare("view_writer");

    let started = Instant::now();
    let out = fx.call(&app, "big", b"");
    assert_trap(&out, TrapKind::HostDenied);
    assert!(out.diff.is_empty());

    // 1,024 overwrites of 64 KiB (64 MiB in all) stop at the 16th.
    let out = fx.call(&app, "overwrite", &1_024u32.to_le_bytes());
    assert_trap(&out, TrapKind::HostDenied);
    assert!(out.diff.is_empty());
    assert_within(started, Duration::from_secs(1));

    // Event audiences count too; 100 events naming a 1 MiB account each are all refused.
    // Past the run's bytes an event is the soft error `emit` returns, which this guest
    // ignores: the run ends `Ok` and keeps none of them. Each refused event still pays for
    // the 1 MiB it was handed (host fuel per byte), 100 MiB of fuel in all, more than a
    // call's default budget, so it runs on a larger one.
    let out = fx
        .engine
        .invoke(&app, host(InvocationKind::Call, "shout", b""), heavy());
    assert_ok(&out);
    assert!(out.events.is_empty());
    let handed = 100 * (1u64 << 20) * FUEL_PER_BYTE;
    assert!(
        out.usage.fuel > handed,
        "100 refused events of 1 MiB cost {} fuel",
        out.usage.fuel
    );
    let out = fx.call(&app, "shout", b"");
    assert_trap(&out, TrapKind::OutOfFuel);
    assert!(out.events.is_empty());

    // Under the cap the same writes succeed: 15 versions of 64 KiB.
    let out = fx.call(&app, "overwrite", &15u32.to_le_bytes());
    assert_ok(&out);
    assert_eq!(out.diff.len(), 1);
}
