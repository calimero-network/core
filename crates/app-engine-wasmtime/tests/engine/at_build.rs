//! What `#[app::at_build]` left in memory is there at the start of every run, costs none of
//! them its fuel, and is the same again after a run changed it.

use calimero_app_host::{Budget, Engine as _, InvocationKind, Outcome};

use crate::common::{assert_ok, built, host_of, invocation};
use crate::fixture::Fixture;

fn number(out: &Outcome) -> u32 {
    assert_ok(out);
    serde_json::from_slice(&out.result).expect("a number")
}

#[test]
fn a_run_starts_with_what_the_build_set_up_and_does_not_pay_for_it() {
    let fx = Fixture::new();
    let app = fx.prepare("at_build");
    let args = br#"{"at":99999}"#;

    let set_up = fx.view(&app, "entry", args);
    let filled_now = fx.view(&app, "entryFilledNow", args);

    assert_eq!(number(&set_up), number(&filled_now));
    // Where wasmtime cannot map a module's memory (macOS), a run pays a unit per byte of it.
    assert!(
        set_up.usage.fuel * 3 < filled_now.usage.fuel,
        "{} fuel with the table set up, {} filling it",
        set_up.usage.fuel,
        filled_now.usage.fuel
    );
}

#[test]
fn a_run_never_sees_what_another_did_to_the_built_memory() {
    let fx = Fixture::new();
    let app = fx.prepare("at_build");
    for _ in 0..2 {
        assert_eq!(number(&fx.view(&app, "bump", b"{}")), 42);
        let _entry = number(&fx.view(&app, "entry", br#"{"at":0}"#));
    }
}

#[test]
fn a_constructor_runs_once_before_the_setup_and_in_no_run() {
    let fx = Fixture::new();
    let app = fx.prepare("at_build");
    for _ in 0..2 {
        let out = fx.view(&app, "constructed", b"{}");
        assert_ok(&out);
        // What it set and `warm` added 40 to, and how often it ran.
        assert_eq!(out.result, b"[41,1]");
    }
}

#[test]
#[ignore = "SQLite is C: scripts/test-sqlite-guest.sh fetches a compiler and runs it"]
fn every_run_of_a_prepared_sqlite_draws_its_own_random_bytes() {
    let fx = Fixture::new();
    let component = built("tests/sqlite_guest").app.component;
    let app = fx.engine.prepare("sqlite-hash", &component).unwrap();
    let draw = |seed| {
        let mut run = invocation(InvocationKind::View, "draw", b"{}");
        run.seed = [seed; 32];
        let out = fx.engine.invoke(&app, host_of(run), Budget::view());
        assert_ok(&out);
        out.result
    };
    assert_ne!(draw(1), draw(2));
}
