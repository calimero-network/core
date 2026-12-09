//! Golden files: each `tests/fixtures/<app>.abi.json` (the `calimero:abi` of an example app
//! under `apps/`, or a crafted one covering every type) against its OpenAPI document and
//! typed clients (TypeScript, Python, Swift, Kotlin) in `tests/golden/`; the kitchen-sink's Kotlin
//! client also as written for the kotlinx.serialization plugin (`kitchen-sink.plugin.kt`), and
//! its Rust `uses` client (`kitchen-sink.uses.rs`, every method opened to apps).
//! `UPDATE_GOLDEN=1 cargo test -p calimero-app-abi` rewrites them; review the diff.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::fs;
use std::path::{Path, PathBuf};

use calimero_app_abi::codegen::rust::{uses_module, Use};
use calimero_app_abi::codegen::{kotlin, python, swift, typescript, KotlinOptions, Target};
use calimero_app_abi::openapi::{document, Info};
use calimero_app_abi::AppAbi;
use serde_json::Value;

const APPS: &[&str] = &["kv-store", "rooms", "forum", "kitchen-sink"];

/// The app whose ABI covers every type: its extra outputs are pinned too.
const KITCHEN_SINK: &str = "kitchen-sink";

fn dir(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(sub)
}

/// `tests/fixtures/<app>.abi.json`, as JSON and read.
fn fixture(app: &str) -> (Value, AppAbi) {
    let path = dir("fixtures").join(format!("{app}.abi.json"));
    let json: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let abi = AppAbi::from_json(&json).unwrap();
    (json, abi)
}

/// The app's OpenAPI document, served under `app` when given.
fn openapi(app: &str, abi: &AppAbi, version: &str, instance: Option<&str>) -> Value {
    document(
        abi,
        &Info {
            title: app.to_owned(),
            version: version.to_owned(),
            app: instance.map(str::to_owned),
        },
    )
}

/// Every output pinned for `app`: (golden file name, generated text).
fn outputs(app: &str) -> Vec<(String, String)> {
    let (json, abi) = fixture(app);
    let doc = openapi(app, &abi, "1.0.0", None);
    let doc = format!("{}\n", serde_json::to_string_pretty(&doc).unwrap());
    // The keys are sorted whatever serde_json's features (`openapi::sorted`).
    assert!(
        doc.find("\"components\"") < doc.find("\"info\""),
        "{app}: keys not sorted"
    );
    let target = Target { name: app };
    let mut out = vec![
        ("openapi.json", doc),
        ("ts", typescript(&abi, &target)),
        ("py", python(&abi, &target)),
        ("swift", swift(&abi, &target)),
        ("kt", kotlin(&abi, &target, &KotlinOptions::default())),
    ];
    if app == KITCHEN_SINK {
        let plugin = KotlinOptions {
            serialization_plugin: true,
            ..KotlinOptions::default()
        };
        out.push(("plugin.kt", kotlin(&abi, &target, &plugin)));
        out.push(("uses.rs", uses_client(&json)));
    }
    out.into_iter()
        .map(|(ext, text)| (format!("{app}.{ext}"), text))
        .collect()
}

#[test]
fn generated_documents_and_clients_match_the_golden_files() {
    let update = std::env::var_os("UPDATE_GOLDEN").is_some();
    let mut stale = Vec::new();
    for app in APPS {
        for (file, actual) in outputs(app) {
            let path = dir("golden").join(&file);
            if update {
                fs::write(&path, actual).unwrap();
            } else if fs::read_to_string(&path).unwrap_or_default() != actual {
                stale.push(file);
            }
        }
    }
    assert!(
        stale.is_empty(),
        "generated output differs from {stale:?} in tests/golden; rerun with UPDATE_GOLDEN=1 and review the diff"
    );
}

/// The Rust client another app calls the kitchen sink through, with every method opened to apps
/// (`allowApps`) so each parameter and result type is written.
fn uses_client(json: &Value) -> String {
    let mut json = json.clone();
    for method in json["methods"].as_object_mut().unwrap().values_mut() {
        // The `uses` client sends neither a byte body nor reads a stream.
        if method["acceptsBody"] == true || method["answersStream"] == true {
            continue;
        }
        method["allowApps"] = serde_json::json!(["*"]);
    }
    let abi = AppAbi::from_json(&json).unwrap();
    let reference = Use {
        name: "sink",
        package: "com.calimero.kitchen-sink",
        version: "1.0.0",
        range: "^1",
        mode: "create",
        methods: &[],
    };
    uses_module(&[(reference, &abi)]).unwrap()
}

/// Every `$ref` in a document names a component it defines.
#[test]
fn every_reference_resolves() {
    fn walk(v: &Value, doc: &Value, missing: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                if let Some(Value::String(r)) = map.get("$ref") {
                    let pointer = r.trim_start_matches('#');
                    if doc.pointer(pointer).is_none() {
                        missing.push(r.clone());
                    }
                }
                map.values().for_each(|v| walk(v, doc, missing));
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, doc, missing)),
            _ => {}
        }
    }
    for app in APPS {
        let (_, abi) = fixture(app);
        let doc = openapi(app, &abi, "1", Some("app-1"));
        let mut missing = Vec::new();
        walk(&doc, &doc, &mut missing);
        assert!(missing.is_empty(), "{app}: unresolved {missing:?}");
        // One operation per client method, named after it.
        let ops: Vec<&str> = doc["paths"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(|p| p.get("post"))
            .map(|op| op["operationId"].as_str().unwrap())
            .collect();
        let methods: Vec<&str> = abi.client_methods().map(|(n, _)| n.as_str()).collect();
        assert_eq!(ops, methods, "{app}");
    }
}
