//! A service's compute component rides in the signed manifest like every artifact.

use serde_json::{json, Value};

use crate::test_support::{
    artifact, bundle_of, manifest_json, merged, open, signed_bundle, signing_key,
};

/// A single-service manifest whose app component is `app.wasm`, plus `extra`.
fn manifest(extra: Value) -> Value {
    let app = json!({ "wasm": artifact("app.wasm", b"app") });
    manifest_json("com.example.compute", merged(app, extra))
}

#[test]
fn a_single_service_bundle_ships_its_compute_component() {
    let data = signed_bundle(
        manifest(json!({ "compute": artifact("compute.wasm", b"job") })),
        &[("app.wasm", b"app"), ("compute.wasm", b"job")],
    );
    let contents = open(data).unwrap().contents().unwrap();
    assert_eq!(contents.wasm[0].bytes.as_deref(), Some(&b"app"[..]));
    assert_eq!(contents.wasm[0].compute.as_deref(), Some(&b"job"[..]));
}

#[test]
fn a_multi_service_bundle_ships_a_compute_component_per_service() {
    let m = manifest_json(
        "com.example.compute",
        json!({
            "services": [
                { "name": "a", "wasm": artifact("a.wasm", b"a"), "compute": artifact("a.compute.wasm", b"ja") },
                { "name": "b", "wasm": artifact("b.wasm", b"b") },
            ],
        }),
    );
    let data = signed_bundle(
        m,
        &[
            ("a.wasm", b"a"),
            ("a.compute.wasm", b"ja"),
            ("b.wasm", b"b"),
        ],
    );
    let contents = open(data).unwrap().contents().unwrap();
    assert_eq!(contents.wasm[0].compute.as_deref(), Some(&b"ja"[..]));
    assert!(contents.wasm[1].compute.is_none());
}

#[test]
fn a_tampered_compute_artifact_is_refused() {
    let data = signed_bundle(
        manifest(json!({ "compute": artifact("compute.wasm", b"job") })),
        &[("app.wasm", b"app"), ("compute.wasm", b"JOB")],
    );
    let err = open(data).unwrap().contents().err().unwrap();
    assert!(format!("{err:#}").contains("compute.wasm"), "{err:#}");
}

#[test]
fn a_compute_artifact_added_after_signing_is_refused() {
    let mut signed = manifest(json!({}));
    let _signer = crate::sign_manifest_json(&mut signed, &signing_key()).unwrap();
    signed["compute"] = artifact("compute.wasm", b"job");
    let data = bundle_of(&signed, &[("app.wasm", b"app"), ("compute.wasm", b"job")]);
    assert!(open(data).is_err());
}

#[test]
fn a_manifest_without_the_field_still_verifies() {
    let data = signed_bundle(manifest(json!({})), &[("app.wasm", b"app")]);
    let contents = open(data).unwrap().contents().unwrap();
    assert!(contents.wasm[0].compute.is_none());
}

#[test]
fn a_single_service_bundle_may_ship_only_a_compute_component() {
    let mut m = manifest(json!({ "compute": artifact("compute.wasm", b"job") }));
    let _removed = m.as_object_mut().unwrap().remove("wasm");
    let data = signed_bundle(m, &[("compute.wasm", b"job")]);
    let contents = open(data).unwrap().contents().unwrap();
    assert_eq!(contents.wasm.len(), 1);
    assert!(contents.wasm[0].bytes.is_none());
    assert_eq!(contents.wasm[0].compute.as_deref(), Some(&b"job"[..]));
}
