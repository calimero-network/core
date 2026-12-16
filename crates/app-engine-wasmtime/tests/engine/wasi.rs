//! What WASI gives a guest: fixed clocks, seeded randomness, stdout and stderr into the app
//! log, and stubs that refuse (no files, no stdin, no terminals, no environment).

use std::time::Duration;
use std::time::Instant;

use calimero_app_engine_wasmtime::MAX_RANDOM_BYTES_PER_CALL;
use calimero_app_host::{Budget, Engine, InvocationKind, TrapKind};

use crate::common::{assert_ok, assert_trap, host, u64_at, ENTRY_TS_MS};
use crate::fixture::{
    compute_budget, compute_engine, compute_host, compute_host_of, compute_invocation, prepare_on,
    Fixture,
};

#[test]
fn stubbed_imports_refuse() {
    let fx = Fixture::new();
    let app = fx.prepare("stubs");
    for (method, expected, why) in [
        (
            "preopens",
            &0u32.to_le_bytes()[..],
            "no preopened directories",
        ),
        ("open", &[1], "opening a path fails"),
        ("stdin", &0u32.to_le_bytes(), "stdin is empty"),
        ("terminals", &[1, 1, 1], "no terminal is present"),
        ("env", &[0, 0, 1], "no variables, arguments or cwd"),
    ] {
        let out = fx.call(&app, method, b"");
        assert_ok(&out);
        assert_eq!(out.result, expected, "{why}");
    }

    assert_trap(&fx.call(&app, "exit", b""), TrapKind::Fault);
    assert_ok(&fx.call(&app, "preopens", b""));
}

/// A component whose code can reach for the network (a dependency's socket or lookup) installs,
/// and every attempt is refused before the host opens a socket: TCP and UDP fail
/// `PermissionDenied` when the socket is created, and a name lookup fails. The guest answers
/// `Opened` (an `AppError`) for a socket that opened.
#[test]
fn a_component_importing_sockets_installs_and_every_socket_call_is_refused() {
    let fx = Fixture::new();
    let app = fx.prepare("sockets");
    for method in ["bind", "connect", "udp"] {
        let out = fx.call(&app, method, b"");
        assert_ok(&out);
        assert_eq!(out.result, b"PermissionDenied", "{method}");
    }
    assert_ok(&fx.call(&app, "lookup", b""));
}

#[test]
fn wall_clock_is_the_entry_timestamp() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    let out = fx.call(&app, "wall", b"");
    assert_ok(&out);
    let seconds = u64_at(&out.result, 0);
    let nanos = u32::from_le_bytes(out.result[8..12].try_into().unwrap());
    assert_eq!(seconds * 1_000 + u64::from(nanos) / 1_000_000, ENTRY_TS_MS);
}

#[test]
fn monotonic_clock_is_fixed_and_sleep_does_not_wait() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    let started = Instant::now();
    let out = fx.call(&app, "monotonic", b"");
    assert_ok(&out);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    let (before, after) = (u64_at(&out.result, 0), u64_at(&out.result, 8));
    assert_eq!(before, after);
}

#[test]
fn logged_randomness_follows_the_seed() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    let (a, b) = (fx.call(&app, "random", b""), fx.call(&app, "random", b""));
    assert_ok(&a);
    assert_eq!(a.result.len(), 32);
    assert_eq!(a.result, b.result);
}

#[test]
fn stdout_and_stderr_lines_go_to_the_log() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    let out = fx.engine.invoke(
        &app,
        host(InvocationKind::Call, "print", b"").with_logs(true),
        Budget::call(),
    );
    assert_ok(&out);
    assert_eq!(out.logs, ["first line", "second line", "partial"]);
}

#[test]
fn stdout_and_stderr_lines_are_dropped_unless_the_host_keeps_logs() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    let out = fx.call(&app, "print", b"");
    assert_ok(&out);
    assert!(out.logs.is_empty(), "{:?}", out.logs);
}

#[test]
fn hash_map_iteration_follows_the_seed_in_every_engine() {
    let compute = compute_engine();
    let replica = Fixture::new();
    for (engine, guest) in [(&compute, "compute_probe"), (&replica.engine, "probe")] {
        let app = prepare_on(engine, guest);
        let run = |seed| engine.invoke(&app, compute_host("hashmap", seed), compute_budget());
        let (a, b, c) = (run(3), run(3), run(4));
        assert_ok(&a);
        assert_eq!(a.result, b.result, "{guest}");
        assert_ne!(a.result, c.result, "{guest}");
    }
}

#[test]
fn random_requests_over_the_per_call_limit_are_denied_in_every_engine() {
    let compute = compute_engine();
    let replica = Fixture::new();
    for (engine, guest) in [(&compute, "compute_probe"), (&replica.engine, "probe")] {
        let app = prepare_on(engine, guest);
        let ask = |len: u64| {
            let mut inv = compute_invocation("random", 1);
            inv.args = len.to_string().into_bytes();
            engine.invoke(&app, compute_host_of(inv), compute_budget())
        };
        assert_ok(&ask(MAX_RANDOM_BYTES_PER_CALL as u64));
        for len in [MAX_RANDOM_BYTES_PER_CALL as u64 + 1, u64::MAX] {
            assert_trap(&ask(len), TrapKind::HostDenied);
        }
    }
}
