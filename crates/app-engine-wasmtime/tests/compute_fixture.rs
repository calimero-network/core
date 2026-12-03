//! The cluster tests' compute fixture on the real engine: its result method takes the outcome
//! shape the node hands it (the whole object, as the SDK's `ComputeOutcome`) and keeps the
//! outputs by `BlobRef`.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

mod common;

use std::sync::Arc;

use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_app_host::{
    blob_refs, Budget, Caller, Engine, Invocation, InvocationKind, MemoryFiles, Outcome, Prepared,
};
use serde_json::{json, Value};

use common::{assert_ok, built, engine, host_of, invocation};

/// Every `BlobRef` in the values the run stored.
fn stored_blob_refs(out: &Outcome) -> Vec<[u8; 32]> {
    out.diff
        .iter()
        .filter_map(|w| w.value.as_deref())
        .flat_map(blob_refs)
        .collect()
}

/// The system calling the fixture's `onDone` with `outcome`, over `files`.
fn on_done(
    engine: &WasmtimeEngine,
    app: &Prepared,
    files: &MemoryFiles,
    outcome: &Value,
) -> Outcome {
    let inv = Invocation {
        caller: Caller::System,
        ..invocation(
            InvocationKind::Call,
            "onDone",
            &serde_json::to_vec(outcome).unwrap(),
        )
    };
    let host = host_of(inv).with_files(Arc::new(files.clone()));
    engine.invoke(app, host, Budget::call())
}

#[test]
fn the_result_method_keeps_the_outputs_of_the_outcome_it_is_given() {
    let cache = tempfile::tempdir().expect("tempdir");
    let engine = engine(cache.path());
    let component = built("../../apps/fixture-compute").app.component;
    let app = engine.prepare("compute-hash", &component).expect("prepare");
    let files = MemoryFiles::default();
    let output = files.insert(b"sealed output");

    let done = json!({
        "run": "r1", "method": "digest", "attempt": 1, "status": "done", "reason": null,
        "result": null,
        "outputs": [{ "id": output, "size": "13", "sha256": "ab".repeat(32) }],
        "usage": { "cpuSeconds": 1.5, "gibSeconds": 0.25, "fuel": "99" },
    });
    let out = on_done(&engine, &app, &files, &done);
    assert_ok(&out);
    let stored = stored_blob_refs(&out);
    assert_eq!(stored.len(), 1, "the output is stored as a BlobRef");
    assert_eq!(hex::encode(stored[0]), output);

    let lost = json!({
        "run": "r2", "method": "digest", "attempt": 3, "status": "failed", "reason": "lost",
        "result": null, "outputs": [],
        "usage": { "cpuSeconds": 0.0, "gibSeconds": 0.0, "fuel": "0" },
    });
    let out = on_done(&engine, &app, &files, &lost);
    assert_ok(&out);
    assert!(stored_blob_refs(&out).is_empty());
}
