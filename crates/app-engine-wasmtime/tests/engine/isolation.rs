//! A run sees only its own invocation: no state survives a call, a view cannot write, and a
//! host panic ends the run, never the engine.

use std::collections::BTreeMap;

use calimero_app_host::{Budget, Engine, InvocationKind, TrapKind};

use crate::common::{assert_ok, assert_trap, host_in, invocation, TestDirectory};
use crate::fixture::Fixture;

#[test]
fn globals_do_not_survive_calls() {
    let fx = Fixture::new();
    let app = fx.prepare("global_counter");
    for _ in 0..2 {
        let out = fx.call(&app, "bump", b"");
        assert_ok(&out);
        assert_eq!(out.result, 1u32.to_le_bytes());
    }
}

#[test]
fn view_writes_trap_host_denied() {
    let fx = Fixture::new();
    let app = fx.prepare("view_writer");
    let out = fx.view(&app, "put", b"");
    assert_trap(&out, TrapKind::HostDenied);
    assert!(out.diff.is_empty());

    let out = fx.call(&app, "put", b"");
    assert_ok(&out);
    assert_eq!(out.diff.len(), 1);
}

#[test]
fn a_host_panic_is_a_fault() {
    let fx = Fixture::new();
    let app = fx.prepare("clock_reader");
    let panicking = host_in(
        invocation(InvocationKind::View, "org", b""),
        BTreeMap::new(),
        TestDirectory { panic_on_org: true },
    );
    let out = fx.engine.invoke(&app, panicking, Budget::view());
    assert_trap(&out, TrapKind::Fault);

    let out = fx.view(&app, "org", b"");
    assert_ok(&out);
    assert_eq!(out.result, b"acme");
}
