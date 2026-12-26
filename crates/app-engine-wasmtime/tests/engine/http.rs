//! `wasi:http`: a view cannot send, a call's request is recorded, and a body the guest never
//! drains cannot hold a node thread.

use std::time::Duration;
use std::time::Instant;

use calimero_app_host::{Budget, Engine, InvocationKind, TrapKind};

use crate::common::{assert_ok, assert_trap, host, trap_kind};
use crate::fixture::{heavy, Fixture};

#[test]
fn outgoing_http_traps_in_views_and_is_recorded_in_calls() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    assert_trap(&fx.view(&app, "fetch", b""), TrapKind::HostDenied);

    // A call may send; with no gate the request is refused (the guest's response
    // future holds the error), and the entry records the attempt.
    let out = fx.call(&app, "fetch", b"");
    assert_ok(&out);
    assert_eq!(out.http.len(), 1);
    assert!(out.http[0].response.is_err());
}

#[test]
fn an_undrained_http_body_cannot_wedge_a_node_thread() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    for (kind, budget) in [
        (InvocationKind::Call, Budget::call()),
        (InvocationKind::View, Budget::view()),
    ] {
        let started = Instant::now();
        let out = fx
            .engine
            .invoke(&app, host(kind, "body_write", b""), budget);
        assert_trap(&out, TrapKind::HostDenied);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }
}

/// What a run hands `wasi:http` stays on the host, outside the guest's memory limit, so each
/// kind of it has a bound of its own and going past it ends the run.
#[test]
fn a_run_cannot_hoard_http_values_on_the_host() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    for method in ["hoard_clones", "hoard_paths", "hoard_bodies"] {
        let out = fx
            .engine
            .invoke(&app, host(InvocationKind::View, method, b""), heavy());
        assert_eq!(trap_kind(&out), Some(TrapKind::HostDenied), "{method}");
    }
    // Refused before any value is kept, not cut to the header count.
    let out = fx.engine.invoke(
        &app,
        host(InvocationKind::View, "hoard_values", b""),
        heavy(),
    );
    assert_ok(&out);
    assert_eq!(out.result, b"0");
}
