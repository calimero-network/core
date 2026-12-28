//! Compute runs in the harness on the sample guest: a call starts a run, the test takes it and
//! ends it, and the result method sees the outcome a node's final would send.

#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::path::Path;
use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use calimero_app_build::build_in_repo_cache;
use calimero_sdk::testing::{ComputeEnd, Failure, Org, StartedCompute, TestApp};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

fn component() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guests/sample");
        build_in_repo_cache(&dir)
            .unwrap_or_else(|e| panic!("build sample: {e}"))
            .app
            .component
    })
}

fn app() -> TestApp {
    TestApp::new(component(), Org::new().members(["bob"]), 1_700_000_000_000)
}

fn start(t: &mut TestApp, rounds: u32, inputs: &[String]) -> String {
    let run = t
        .as_("bob")
        .call(
            "startChecksum",
            json!({ "rounds": rounds, "inputs": inputs }),
        )
        .unwrap();
    run.as_str().unwrap().to_owned()
}

fn outcome(t: &mut TestApp, run: &str) -> Value {
    t.as_("bob").view("outcome", json!({ "run": run })).unwrap()
}

#[test]
fn a_started_run_is_handed_out_and_its_outcome_reaches_the_result_method() {
    let mut t = app();
    let input = t.add_file(b"rows");
    let run = start(&mut t, 3, &[input.id()]);

    assert_eq!(
        t.take_compute_starts(),
        [StartedCompute {
            run: run.clone(),
            method: "checksum".to_owned(),
            args: json!({ "rounds": 3 }),
            inputs: vec![input],
        }]
    );
    assert!(
        t.take_compute_starts().is_empty(),
        "each run is handed out once"
    );
    assert_eq!(t.active_compute_runs(), std::slice::from_ref(&run));

    let end = ComputeEnd::Done {
        result: json!("sum"),
        outputs: vec![b"out".to_vec()],
    };
    t.deliver_compute(&run, end).unwrap();
    let output = hex::encode(Sha256::digest(b"out"));
    let result = STANDARD.encode(br#""sum""#);
    assert_eq!(
        outcome(&mut t, &run),
        json!(format!("done||{result}|{output}"))
    );
    let file = calimero_sdk::BlobRef::parse(&output).unwrap();
    assert_eq!(t.file(&file).as_deref(), Some(&b"out"[..]));
    assert!(t.active_compute_runs().is_empty());

    let again = t.deliver_compute(&run, ComputeEnd::Cancelled);
    assert!(
        matches!(&again, Err(Failure::Refused { status: 404, code }) if code == "UNKNOWN_RUN"),
        "{again:?}"
    );
}

#[test]
fn a_cancel_is_handed_out_and_a_failure_or_cancel_reaches_the_result_method() {
    let mut t = app();
    let (a, b) = (start(&mut t, 1, &[]), start(&mut t, 2, &[]));
    assert_eq!(
        start(&mut t, 1, &[]),
        a,
        "the same run again is the run started"
    );
    assert_eq!(t.take_compute_starts().len(), 2);
    t.as_("bob")
        .call("cancelChecksum", json!({ "run": a }))
        .unwrap();
    assert_eq!(t.take_compute_cancels(), std::slice::from_ref(&a));

    t.deliver_compute(&a, ComputeEnd::Cancelled).unwrap();
    assert_eq!(outcome(&mut t, &a), json!("cancelled|||"));
    let failed = ComputeEnd::Failed {
        reason: "fuel".to_owned(),
    };
    t.deliver_compute(&b, failed).unwrap();
    assert_eq!(outcome(&mut t, &b), json!("failed|fuel||"));
}

#[test]
fn a_refused_start_records_no_run_and_a_result_method_stays_the_nodes() {
    let mut t = app();
    let not_a_file = "ab".repeat(32);
    let r = t.as_("bob").call(
        "startChecksum",
        json!({ "rounds": 3, "inputs": [not_a_file] }),
    );
    assert!(
        matches!(&r, Err(Failure::App { code, .. }) if code == "Compute"),
        "{r:?}"
    );
    assert!(t.take_compute_starts().is_empty());
    assert!(t.active_compute_runs().is_empty());

    let direct = t.as_("bob").call("onChecksum", json!({}));
    assert!(
        matches!(&direct, Err(Failure::App { code, .. }) if code == "WrongKind"),
        "{direct:?}"
    );
}
