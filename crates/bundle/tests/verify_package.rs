//! `verify_package` over the conformance vectors: the node's whole package check, signature
//! to the "ships WASM" rule, in one call.

#![allow(clippy::unwrap_used, reason = "a test's panic is its report")]

use std::path::Path;
use std::sync::Arc;

use calimero_bundle::verify_package;
use semver::Version;

fn vector(name: &str) -> Arc<[u8]> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/conformance")
        .join(format!("{name}.mpk"));
    std::fs::read(path).unwrap().into()
}

fn runtime() -> Version {
    Version::parse("1.0.0-rc.44").unwrap()
}

#[test]
fn a_package_with_wasm_is_accepted() {
    let (bundle, contents) = verify_package(vector("app"), &runtime()).unwrap();
    assert_eq!(bundle.manifest().package, "com.example.app");
    assert_eq!(contents.wasm.len(), 1);
}

#[test]
fn a_package_without_wasm_is_refused() {
    for name in ["refuse-empty", "refuse-frontend-only"] {
        let err = verify_package(vector(name), &runtime()).err().unwrap();
        assert_eq!(format!("{err:#}"), "the package ships no WASM", "{name}");
    }
}

#[test]
fn a_pre_release_runtime_is_compared_as_semver() {
    // 999.0.0 needs 999.0.0 or later: a pre-release of it is earlier, one of the next patch is later.
    let before = Version::parse("999.0.0-rc.1").unwrap();
    let after = Version::parse("999.0.1-rc.1").unwrap();
    assert!(verify_package(vector("refuse-runtime-too-new"), &before).is_err());
    assert!(verify_package(vector("refuse-runtime-too-new"), &after).is_ok());
}
