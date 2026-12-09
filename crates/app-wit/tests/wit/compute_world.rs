//! The `compute` world: an app's compute methods as their own component, run on job nodes.
//! Its imports are its whole sandbox, so what it must not import is pinned here too.

use calimero_app_wit::{compute_allowed_imports, COMPUTE_WORLD};

use crate::common::{app_interface, set, Wit};

#[test]
fn the_world_is_named_at_the_package_version() {
    assert_eq!(COMPUTE_WORLD, app_interface("compute"));
}

#[test]
fn imports_exactly_the_allow_list() {
    assert_eq!(
        Wit::load().imports("compute"),
        set(compute_allowed_imports())
    );
}

#[test]
fn exports_only_run() {
    assert_eq!(Wit::load().only_export("compute"), "run");
}

#[test]
fn has_no_state_xcall_runs_or_http() {
    let imports = Wit::load().imports("compute");
    for interface in [
        "storage", "rebuild", "xcall", "context", "events", "action", "search", "crypto", "bytes",
        "runs",
    ] {
        assert!(!imports.contains(&app_interface(interface)), "{interface}");
    }
    assert!(imports.iter().all(|i| !i.starts_with("wasi:http/")));
    assert!(imports.contains(&app_interface("job")));
}
