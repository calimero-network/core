use calimero_primitives::application::ApplicationId;
use serde_json::{json, Value};

use crate::test_support::{manifest, manifest_json, merged};
use crate::BundleManifest;

/// A small single-service manifest with display metadata, plus `extra`.
fn chat(extra: Value) -> BundleManifest {
    let base = json!({
        "metadata": { "name": "Mero Chat" },
        "wasm": { "path": "app.wasm", "hash": "00", "size": 10 },
    });
    manifest("com.example.deeplink", merged(base, extra))
}

/// Each artifact's manifest field and archive path, in [`BundleManifest::artifacts`] order.
fn artifact_fields(manifest: &BundleManifest) -> Vec<(String, String)> {
    manifest
        .artifacts()
        .into_iter()
        .map(|(field, artifact)| (field, artifact.path.clone()))
        .collect()
}

/// Every absent optional field must serialize as before it existed: an emitted `null` or
/// empty list would change every signed payload.
#[test]
fn absent_optional_fields_leave_the_manifest_bytes_unchanged() {
    assert_eq!(
        serde_json::to_string(&chat(json!({}))).unwrap(),
        r#"{"version":"1.0","package":"com.example.deeplink","appVersion":"1.0.0","minRuntimeVersion":"0.1.0","metadata":{"name":"Mero Chat","tags":[]},"wasm":{"path":"app.wasm","hash":"00","size":10}}"#
    );
}

#[test]
fn frontend_aliases_round_trip_and_stay_off_the_wire_when_empty() {
    let with = chat(json!({ "frontendAliases": ["https://old.example"] }));
    assert_eq!(with.frontend_aliases, vec!["https://old.example"]);

    let without = chat(json!({}));
    assert!(without.frontend_aliases.is_empty());
    assert!(serde_json::to_value(&without)
        .unwrap()
        .get("frontendAliases")
        .is_none());
}

#[test]
fn handlers_read_a_slug_or_nothing() {
    let named = chat(json!({ "handlers": { "slug": "mero-chat" } }));
    assert_eq!(
        named.handlers.expect("handlers").slug.as_deref(),
        Some("mero-chat")
    );
    let empty = chat(json!({ "handlers": {} }));
    assert!(empty.handlers.expect("an empty block").slug.is_none());
}

#[test]
fn build_info_reads_where_the_sdk_came_from() {
    let manifest = chat(json!({ "buildInfo": {
        "sdkSource": "git",
        "sdkVersion": "0.11.0-rc.34",
        "sdkRev": "6c6fb4ab4fe02500ab1262c643f52dcc6d6278bf",
    } }));
    let build_info = manifest.build_info.expect("buildInfo");
    assert_eq!(build_info.sdk_source.as_deref(), Some("git"));
    assert_eq!(build_info.sdk_version.as_deref(), Some("0.11.0-rc.34"));
    assert_eq!(
        build_info.sdk_rev.as_deref(),
        Some("6c6fb4ab4fe02500ab1262c643f52dcc6d6278bf")
    );
}

#[test]
fn the_guide_rides_in_the_manifest() {
    let guide = "## Overview\nA chat app.\n\n## Procedures\n### Send a message\nCall `send`.\n";
    let mut manifest = chat(json!({}));
    manifest.metadata.as_mut().expect("metadata").guide = Some(guide.to_owned());

    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["metadata"]["guide"], guide);
    let reparsed: BundleManifest = serde_json::from_value(json).unwrap();
    assert_eq!(
        reparsed.metadata.expect("metadata").guide.as_deref(),
        Some(guide)
    );
}

/// A bundle's id derives from its package and signer, never from its metadata.
#[test]
fn metadata_does_not_shift_the_bundle_app_id() {
    let id = |m: &BundleManifest| ApplicationId::for_bundle(&m.package, "did:key:z6MkExample");
    let with_author = chat(json!({ "metadata": { "name": "Mero Chat", "author": "Acme" } }));
    assert_eq!(
        id(&with_author).expect("with"),
        id(&chat(json!({}))).expect("without")
    );
}

#[test]
fn frontend_files_are_artifacts_the_node_path_checks() {
    let manifest = chat(json!({ "frontend": {
        "entry": "frontend/index.html",
        "files": [
            { "path": "frontend/index.html", "hash": "00", "size": 1 },
            { "path": "frontend/assets/app.js", "hash": "00", "size": 1 },
        ],
    } }));
    let expected = [
        ("wasm", "app.wasm"),
        ("frontend.files[0]", "frontend/index.html"),
        ("frontend.files[1]", "frontend/assets/app.js"),
    ]
    .map(|(f, p)| (f.to_owned(), p.to_owned()));
    assert_eq!(artifact_fields(&manifest), expected);
}

#[test]
fn compute_components_are_artifacts_the_node_path_checks() {
    let single = chat(json!({ "compute": { "path": "job.wasm", "hash": "00", "size": 1 } }));
    let fields: Vec<_> = single.artifacts().into_iter().map(|(f, _)| f).collect();
    assert_eq!(fields, ["wasm", "compute"]);

    let services: BundleManifest = serde_json::from_value(manifest_json(
        "p",
        json!({ "services": [{
            "name": "a",
            "wasm": { "path": "a.wasm", "hash": "00", "size": 1 },
            "compute": { "path": "a.job.wasm", "hash": "00", "size": 1 },
        }] }),
    ))
    .unwrap();
    let fields: Vec<_> = services.artifacts().into_iter().map(|(f, _)| f).collect();
    assert_eq!(fields, ["services[0].wasm", "services[0].compute"]);
}

#[test]
fn single_and_multi_service_bundles_read_alike() {
    let single = chat(json!({}));
    assert!(single.service_names().is_empty() && !single.is_multi_service());
    let code = single.wasm_artifacts();
    assert_eq!(code.len(), 1);
    assert_eq!(code[0].name, None);

    let service = |name: &str| json!({ "name": name, "wasm": { "path": format!("{name}.wasm"), "hash": "00", "size": 1 } });
    let multi = manifest("p", json!({ "services": [service("a"), service("b")] }));
    assert_eq!(multi.service_names(), ["a", "b"]);
    assert!(multi.is_multi_service());
    let names: Vec<_> = multi.wasm_artifacts().iter().map(|a| a.name).collect();
    assert_eq!(names, [Some("a"), Some("b")]);

    assert!(manifest("p", json!({})).wasm_artifacts().is_empty());
}
