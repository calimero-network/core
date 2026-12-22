//! What `#[app::at_build]` left in memory is there at the start of every run, costs none of
//! them its fuel, and is the same again after a run changed it.

use calimero_app_host::Outcome;

use crate::common::assert_ok;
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
