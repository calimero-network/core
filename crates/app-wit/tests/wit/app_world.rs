//! The `app` world: what every app component targets.

use calimero_app_wit::{allowed_imports, WORLD};

use crate::common::{app_interface, set, Wit};

#[test]
fn the_world_is_named_at_the_package_version() {
    assert_eq!(WORLD, app_interface("app"));
}

#[test]
fn imports_exactly_the_allow_list() {
    assert_eq!(Wit::load().imports("app"), set(allowed_imports()));
    assert_eq!(allowed_imports().len(), 24);
}

#[test]
fn exports_only_handle() {
    assert_eq!(Wit::load().only_export("app"), "handle");
}

#[test]
fn does_not_import_job() {
    assert!(!Wit::load().imports("app").contains(&app_interface("job")));
}

#[test]
fn the_blobs_interface_and_the_runs_functions_of_removed_routes_are_gone() {
    let wit = Wit::load();
    assert!(!wit.imports("app").contains(&app_interface("blobs")));
    assert!(!wit.imports("app").contains(&app_interface("search")));
    for gone in [
        "uploader",
        "publish",
        "grant-export",
        "request-public",
        "make-private",
    ] {
        assert!(!wit.declares("runs", gone), "runs.{gone}");
    }
    for kept in ["start", "cancel"] {
        assert!(wit.declares("runs", kept), "runs.{kept}");
    }
    for kept in ["create", "create-typed", "open", "info"] {
        assert!(wit.declares("files", kept), "files.{kept}");
    }
}

#[test]
fn send_with_bytes_and_received_are_in_the_world() {
    let wit = Wit::load();
    assert!(wit.declares("xcall", "send-with-bytes"));
    assert!(wit.declares("bytes", "received"));
}
