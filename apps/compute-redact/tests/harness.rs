//! compute-redact on the real engine, with an org of an owner, an admin, two members and a guest.
//! The harness places no run on a job node: a test takes the runs a call started and ends each
//! one with `deliver_compute`, as a node's final would.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use calimero_app_build::{build_component, build_compute_component};
use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_app_host::Engine;
use calimero_sdk::testing::{ComputeEnd, Failure, Org, TestApp};
use serde_json::{json, Value};

/// The test's own target dir (`<target>/tmp`'s parent), so the guest shares its deps.
fn target() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("..")
}

fn component() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        build_component(Path::new(env!("CARGO_MANIFEST_DIR")), &target())
            .unwrap_or_else(|e| panic!("build compute-redact: {e}"))
            .component
    })
}

fn compute_component() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        build_compute_component(Path::new(env!("CARGO_MANIFEST_DIR")), &target())
            .unwrap_or_else(|e| panic!("build compute-redact's compute component: {e}"))
            .component
    })
}

fn app() -> TestApp {
    TestApp::new(
        component(),
        Org::new()
            .admins(["ada"])
            .members(["bob", "cy"])
            .guests(["gus"]),
        1_700_000_000_000,
    )
}

fn app_with_policy() -> TestApp {
    let mut t = app();
    t.as_("ada")
        .call("setPolicy", json!({ "policy": policy() }))
        .unwrap();
    t
}

fn code<T: std::fmt::Debug>(r: Result<T, Failure>) -> String {
    match r {
        Err(Failure::App { code, .. }) => code,
        other => panic!("expected an app failure, got {other:?}"),
    }
}

fn policy() -> Value {
    json!({ "salt": "pepper", "columns": { "email": "mask", "name": "pseudonym" } })
}

/// The job `who` submits `bytes` as; the job's id.
fn submit_own(t: &mut TestApp, who: &str, bytes: &[u8]) -> Value {
    t.as_(who)
        .call_with_body("submit", json!({}), bytes)
        .unwrap()
}

/// Every job `who` may see, page by page through `next`.
fn all_jobs(t: &mut TestApp, who: &str) -> Vec<Value> {
    let (mut jobs, mut after) = (Vec::new(), Value::Null);
    loop {
        let page = t.as_(who).view("jobs", json!({ "after": after })).unwrap();
        jobs.extend(page["jobs"].as_array().unwrap().iter().cloned());
        after = page["next"].clone();
        if after.is_null() {
            return jobs;
        }
    }
}

#[test]
fn only_admins_set_the_policy() {
    let mut t = app();
    for who in ["bob", "gus"] {
        let r = t.as_(who).call("setPolicy", json!({ "policy": policy() }));
        assert_eq!(code(r), "AdminsOnly", "{who}");
    }
    t.as_("ada")
        .call("setPolicy", json!({ "policy": policy() }))
        .unwrap();
    t.as_("owner")
        .call("setPolicy", json!({ "policy": policy() }))
        .unwrap();
}

#[test]
fn a_policy_needs_a_salt() {
    let mut t = app();
    let bad = json!({ "salt": "", "columns": {} });
    let r = t.as_("ada").call("setPolicy", json!({ "policy": bad }));
    assert_eq!(code(r), "BadPolicy");
}

#[test]
fn submit_needs_a_policy_a_member_and_a_body() {
    let mut t = app();
    let csv = b"name,email\nJane,jane@acme.com\n";
    let r = t.as_("bob").call_with_body("submit", json!({}), csv);
    assert_eq!(code(r), "NoPolicy");

    t.as_("ada")
        .call("setPolicy", json!({ "policy": policy() }))
        .unwrap();
    let r = t.as_("gus").call_with_body("submit", json!({}), csv);
    assert_eq!(code(r), "MembersOnly");
    let r = t.as_("bob").call("submit", json!({}));
    assert_eq!(code(r), "NoBody");
    t.as_("bob")
        .call_with_body("submit", json!({}), csv)
        .unwrap();
}

#[test]
fn a_job_is_seen_by_its_submitter_and_admins_only() {
    let mut t = app_with_policy();
    let id = submit_own(&mut t, "bob", b"name\nJane\n");
    let id = id.as_str().unwrap().to_owned();

    let job = t.as_("bob").view("job", json!({ "id": id })).unwrap();
    assert_eq!(job["submitter"], "bob");
    assert_eq!(job["policyHash"].as_str().unwrap().len(), 64);
    assert!(!job.to_string().contains("pepper"));
    t.as_("ada").view("job", json!({ "id": id })).unwrap();
    let r = t.as_("cy").view("job", json!({ "id": id }));
    assert_eq!(code(r), "NotFound");

    assert_eq!(all_jobs(&mut t, "bob").len(), 1);
    assert_eq!(all_jobs(&mut t, "ada").len(), 1);
    assert!(all_jobs(&mut t, "cy").is_empty());
}

#[test]
fn the_compute_component_imports_only_what_a_job_node_allows() {
    let engine = WasmtimeEngine::for_compute().expect("compute engine");
    engine
        .prepare("compute-redact", compute_component())
        .unwrap_or_else(|e| panic!("a job node refuses the compute component: {e}"));
}

#[test]
fn jobs_past_one_page_are_all_reachable_through_the_cursor() {
    let mut t = app_with_policy();
    for n in 0..120 {
        submit_own(
            &mut t,
            ["bob", "cy"][n % 2],
            format!("name\n{n}\n").as_bytes(),
        );
    }
    let first = t.as_("ada").view("jobs", json!({})).unwrap();
    assert!(!first["next"].is_null(), "more than one page");

    let ids = |jobs: Vec<Value>| -> Vec<String> {
        jobs.iter()
            .map(|j| j["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let everyone = ids(all_jobs(&mut t, "ada"));
    assert_eq!(everyone.len(), 120);
    assert!(
        everyone.windows(2).all(|w| w[0] < w[1]),
        "oldest first, none twice"
    );
    for who in ["bob", "cy"] {
        let own = all_jobs(&mut t, who);
        assert_eq!(own.len(), 60, "{who}");
        assert!(own.iter().all(|j| j["submitter"] == who));
        assert!(
            own.iter().all(|j| j["preview"].is_null()),
            "a list holds no preview rows"
        );
    }
}

/// A done run that returned `result` and wrote `outputs`.
fn done(result: Value, outputs: &[&[u8]]) -> ComputeEnd {
    ComputeEnd::Done {
        result,
        outputs: outputs.iter().map(|o| o.to_vec()).collect(),
    }
}

/// Submits a three-row CSV as bob, in parts of two rows, and ends its preview run.
fn previewed(t: &mut TestApp) -> String {
    let id = t
        .as_("bob")
        .call_with_body("submit", json!({ "rowsPerPart": 2 }), b"name\nJane\nJo\nJim\n")
        .unwrap();
    let [preview] = <[_; 1]>::try_from(t.take_compute_starts()).unwrap();
    assert_eq!(preview.method, "preview");
    assert_eq!(preview.args["job"], id);
    let result = json!({
        "header": ["name"], "rows": [["a"], ["b"], ["c"]], "total_rows": "3", "cells": "3",
    });
    t.deliver_compute(&preview.run, done(result, &[])).unwrap();
    id.as_str().unwrap().to_owned()
}

#[test]
fn a_job_runs_its_preview_then_one_run_per_part_and_ends_done() {
    let mut t = app_with_policy();
    let id = previewed(&mut t);

    let parts = t.take_compute_starts();
    let rows: Vec<_> = parts.iter().map(|p| (p.method.as_str(), p.args["start"].clone())).collect();
    assert_eq!(rows, [("redact", json!(0)), ("redact", json!(2))]);
    let job = t.as_("bob").view("job", json!({ "id": id })).unwrap();
    assert_eq!(job["parts"][0]["status"], "running");
    assert_eq!(job["parts"][1]["status"], "running");

    for (i, part) in parts.iter().enumerate() {
        let output = format!("name\nx{i}\n");
        let result = json!({ "rows": "2", "cells": "2" });
        t.deliver_compute(&part.run, done(result, &[output.as_bytes()])).unwrap();
    }
    let job = t.as_("bob").view("job", json!({ "id": id })).unwrap();
    assert_eq!(job["status"], "done");
    let kept = job["parts"][1]["output"].as_str().unwrap();
    let kept = calimero_sdk::BlobRef::parse(kept).unwrap();
    assert_eq!(t.file(&kept).unwrap(), b"name\nx1\n");
    assert!(t.active_compute_runs().is_empty());
}

#[test]
fn a_failed_part_fails_its_job_and_the_next_job_still_starts() {
    let mut t = app_with_policy();
    let id = previewed(&mut t);
    let parts = t.take_compute_starts();
    let fuel = ComputeEnd::Failed {
        reason: "fuel".to_owned(),
    };
    t.deliver_compute(&parts[0].run, fuel).unwrap();
    let job = t.as_("bob").view("job", json!({ "id": id })).unwrap();
    assert_eq!(job["status"], "failed");
    assert_eq!(job["reason"], "fuel");

    submit_own(&mut t, "bob", b"name\nJane\n");
    let [next] = <[_; 1]>::try_from(t.take_compute_starts()).unwrap();
    assert_eq!(next.method, "preview");
}
