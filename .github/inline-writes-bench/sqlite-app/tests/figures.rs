//! What a statement and a load cost on the engine alone, as one JSON line after `FIGURES `.

use std::path::Path;
use std::time::Instant;

use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_app_host::Engine as _;
use calimero_sdk::testing::{Org, TestApp};
use serde_json::json;

const LOADS: usize = 5;
const RUNS: usize = 2_000;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

#[test]
fn figures() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("guest");
    let component = calimero_app_build::build_component(dir, &target)
        .unwrap()
        .component;
    let (mut compile, mut load) = (Vec::new(), Vec::new());
    for _ in 0..LOADS {
        let cache = tempfile::tempdir().unwrap();
        for into in [&mut compile, &mut load] {
            let engine = WasmtimeEngine::new(cache.path().to_owned(), &[7; 32]).unwrap();
            let at = Instant::now();
            let _app = engine.prepare("sqlite", &component).unwrap();
            into.push(at.elapsed().as_secs_f64() * 1e3);
        }
    }
    let mut t = TestApp::new(&component, Org::new(), 1_700_000_000_000);
    let value = "v".repeat(300);
    let mut rows = Vec::new();
    for view in [false, true] {
        let mut cpu = Vec::new();
        for _ in 0..RUNS {
            if view {
                let _ = t.as_("owner").view("get", json!({ "key": "k" })).unwrap();
            } else {
                let _ = t.as_("owner").call("set", json!({ "key": "k", "value": value })).unwrap();
            }
            cpu.push(t.last_usage().cpu.as_secs_f64() * 1e6);
        }
        let last = t.last_usage();
        rows.push(json!({
            "statement": if view { "SELECT" } else { "INSERT" },
            "fuel": last.fuel, "cpuUs": median(cpu), "peakMemoryBytes": last.peak_memory,
        }));
    }
    println!(
        "FIGURES {}",
        json!({
            "componentBytes": component.len(),
            "compileMs": median(compile), "loadFromDiskMs": median(load), "statements": rows,
        })
    );
}
