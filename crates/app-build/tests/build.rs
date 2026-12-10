//! Building guests into components: imports, the lifted ABI, the compute component, and
//! which `.wasm` a build packages.

mod common;

use calimero_app_build::{abi_of, build_component, build_components, imports_of};
use calimero_app_wit::{allowed_imports, compute_allowed_imports, COMPUTE_WORLD};
use serde_json::json;

use common::{assert_world_imports, guest, repo, shared_target};

/// The world every guest here is built against.
const APP_WORLD: &str = "calimero:app@1.0.8";

#[test]
fn echo_guest_builds_into_a_component_with_only_world_imports() {
    let built = build_component(&guest("echo"), &shared_target()).expect("build");

    assert_world_imports("echo", &built.imports, allowed_imports());
    assert_eq!(built.imports, imports_of(&built.component).unwrap());

    let expected = json!({ "world": APP_WORLD, "methods": { "echo": { "kind": "call" } } });
    assert_eq!(built.abi, Some(expected.clone()));
    assert_eq!(abi_of(&built.component).unwrap(), Some(expected));
}

/// The cluster fixtures build into components that import only the world's interfaces and
/// carry an ABI.
#[test]
fn fixtures_build_with_world_imports_only() {
    for name in ["fixture-kv", "team-space"] {
        let built = build_component(&repo(&format!("apps/{name}")), &shared_target())
            .unwrap_or_else(|e| panic!("build {name}: {e}"));
        assert_world_imports(name, &built.imports, allowed_imports());
        assert!(built.abi.is_some(), "{name}: no ABI");
    }
}

#[test]
fn a_crate_with_compute_methods_builds_a_second_component_that_cannot_reach_state_or_http() {
    let built = build_components(&repo("apps/fixture-compute"), &shared_target()).expect("build");
    let compute = built.compute.expect("a compute component");

    assert_world_imports("compute", &compute.imports, compute_allowed_imports());
    let abi = compute.abi.expect("a compute ABI");
    assert_eq!(abi["world"], COMPUTE_WORLD);
    let methods = abi["methods"].as_object().expect("methods");
    assert_eq!(
        methods.keys().collect::<Vec<_>>(),
        [
            "append",
            "big",
            "burn",
            "chain",
            "chatter",
            "check",
            "digest",
            "digestBrief",
            "digestMake",
            "digestThen",
            "digestUnkept",
            "echo",
            "endless",
            "failLoudly",
            "hog",
            "linger",
            "peek",
            "quiet",
            "redacting",
            "runner",
            "spin",
            "through"
        ]
    );
    assert!(methods.values().all(|m| m["kind"] == "compute"));

    let app = built.app;
    assert_ne!(app.component, compute.component);
    assert!(app
        .imports
        .iter()
        .any(|i| i.starts_with("calimero:app/storage")));
    assert!(app
        .imports
        .iter()
        .all(|i| !i.starts_with("calimero:app/job@")));
    assert_eq!(app.abi.expect("an app ABI")["world"], APP_WORLD);
}

#[test]
fn a_crate_without_compute_methods_builds_one_component() {
    let built = build_components(&guest("echo"), &shared_target()).expect("build");
    assert!(built.compute.is_none());
    assert!(!built.app.component.is_empty());
}

/// A `cdylib` dependency emits a `.wasm` too; the crate's own one is the component.
#[test]
fn a_crate_with_a_cdylib_dependency_packages_its_own_component() {
    let built = build_component(&guest("chain/top"), &shared_target()).expect("build");
    let abi = built.abi.expect("an ABI");
    let methods = abi["methods"].as_object().expect("methods");
    assert_eq!(methods.keys().collect::<Vec<_>>(), ["top_only"]);
}

/// A crate that builds only an rlib makes no component, whatever its dependencies made.
#[test]
fn a_crate_that_builds_no_wasm_is_refused_by_name() {
    let Err(e) = build_component(&guest("chain/no-wasm"), &shared_target()) else {
        panic!("a crate with no wasm artifact built a component");
    };
    assert!(e.to_string().contains("produced no .wasm artifact"), "{e}");
}
