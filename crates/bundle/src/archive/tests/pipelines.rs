//! A package's pipelines ride in the signed manifest like every artifact.

use serde_json::{json, Value};

use crate::test_support::{artifact, manifest_json, merged, open, signed_bundle};
use crate::{BundleManifest, MAX_PIPELINES_PER_PACKAGE};

/// A compute-only manifest (`compute.wasm`), plus `extra`.
fn manifest(extra: Value) -> Value {
    let compute = json!({ "compute": artifact("compute.wasm", b"job") });
    manifest_json("com.example.pipelines", merged(compute, extra))
}

/// [`manifest`] declaring `pipelines`.
fn with_pipelines(pipelines: Vec<Value>) -> Value {
    manifest(json!({ "pipelines": pipelines }))
}

#[test]
fn a_manifest_with_pipelines_round_trips() {
    let m = with_pipelines(vec![artifact("pipelines/a.yaml", b"a: 1")]);
    let parsed: BundleManifest = serde_json::from_value(m).unwrap();
    assert_eq!(parsed.pipelines.len(), 1);
    let back = serde_json::to_value(&parsed).unwrap();
    assert_eq!(back["pipelines"][0]["path"], "pipelines/a.yaml");
    let plain: BundleManifest = serde_json::from_value(manifest(json!({}))).unwrap();
    assert!(serde_json::to_value(&plain)
        .unwrap()
        .get("pipelines")
        .is_none());
}

#[test]
fn a_bundle_ships_its_pipeline_files() {
    let data = signed_bundle(
        with_pipelines(vec![artifact("pipelines/a.yaml", b"a: 1")]),
        &[("compute.wasm", b"job"), ("pipelines/a.yaml", b"a: 1")],
    );
    let contents = open(data).unwrap().contents().unwrap();
    assert_eq!(contents.wasm[0].pipelines.len(), 1);
    assert_eq!(contents.wasm[0].pipelines[0].0, "pipelines/a.yaml");
    assert_eq!(&*contents.wasm[0].pipelines[0].1, b"a: 1");
}

#[test]
fn a_service_ships_its_pipeline_files() {
    let m = manifest_json(
        "com.example.pipelines",
        json!({
            "services": [{
                "name": "a",
                "wasm": artifact("a.wasm", b"a"),
                "pipelines": [artifact("p.yaml", b"p: 1")],
            }],
        }),
    );
    let data = signed_bundle(m, &[("a.wasm", b"a"), ("p.yaml", b"p: 1")]);
    let contents = open(data).unwrap().contents().unwrap();
    assert_eq!(&*contents.wasm[0].pipelines[0].1, b"p: 1");
}

#[test]
fn a_pipeline_whose_hash_does_not_match_is_refused() {
    let data = signed_bundle(
        with_pipelines(vec![artifact("pipelines/a.yaml", b"a: 1")]),
        &[("compute.wasm", b"job"), ("pipelines/a.yaml", b"a: 2")],
    );
    let err = open(data).unwrap().contents().err().unwrap();
    assert!(format!("{err:#}").contains("pipelines/a.yaml"), "{err:#}");
}

#[test]
fn a_pipeline_larger_than_its_declared_size_is_refused() {
    let big = vec![b'#'; 4096];
    let mut declared = artifact("pipelines/a.yaml", &big);
    declared["size"] = 10.into();
    let data = signed_bundle(
        with_pipelines(vec![declared]),
        &[("compute.wasm", b"job"), ("pipelines/a.yaml", &big)],
    );
    assert!(open(data).unwrap().contents().is_err());
}

#[test]
fn more_than_the_maximum_pipelines_are_refused() {
    let many = (0..=MAX_PIPELINES_PER_PACKAGE)
        .map(|i| artifact(&format!("p{i}.yaml"), b"x"))
        .collect();
    let data = signed_bundle(with_pipelines(many), &[("compute.wasm", b"job")]);
    let err = open(data).err().unwrap();
    assert!(format!("{err:#}").contains("pipelines"), "{err:#}");
}
