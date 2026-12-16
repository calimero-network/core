//! The package name a manifest may carry.

use std::sync::Arc;

use serde_json::json;

use crate::test_support::{artifact, manifest_json, open, signed_bundle};

use super::super::MAX_PACKAGE_NAME_BYTES;

fn bundle_named(package: &str) -> Arc<[u8]> {
    let m = manifest_json(package, json!({ "wasm": artifact("app.wasm", b"app") }));
    signed_bundle(m, &[("app.wasm", b"app")])
}

#[test]
fn a_package_name_at_the_cap_is_taken_and_one_over_is_refused() {
    let at = "p".repeat(MAX_PACKAGE_NAME_BYTES);
    assert!(open(bundle_named(&at)).is_ok());
    let err = open(bundle_named(&format!("{at}p"))).err().unwrap();
    assert!(format!("{err:#}").contains("package"), "{err:#}");
}
