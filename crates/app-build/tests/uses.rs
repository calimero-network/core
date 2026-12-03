//! `uses`: declarations, the lock, the vendored ABIs and the module generated from them.

use std::fs;
use std::path::Path;

use calimero_app_build::uses::{abi_path, check, declared, module, read_lock, vendor, LOCK_FILE};
use serde_json::{json, Value};
use tempfile::TempDir;

/// A crate that declares one reference, `kv`, calling only `get`.
const CARGO: &str = r#"
[package]
name = "x"
version = "0.1.0"
[package.metadata.calimero.uses]
kv = { package = "com.example.kv", range = "^0.1", mode = "attach", methods = ["get"] }
"#;

/// A release of `com.example.kv`: `get` and `set`.
fn kv_abi() -> Value {
    json!({
        "abiVersion": 1,
        "methods": {
            "get": { "kind": "view", "params": [["key", "string"]], "returns": "option<string>", "allowApps": ["*"] },
            "set": { "kind": "call", "params": [["key", "string"]], "allowApps": ["*"] },
        },
        "errors": { "Empty": {} },
    })
}

/// A crate whose `Cargo.toml` is `cargo`.
fn crate_with(cargo: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    set_cargo(dir.path(), cargo);
    dir
}

fn set_cargo(dir: &Path, cargo: &str) {
    fs::write(dir.join("Cargo.toml"), cargo).expect("write Cargo.toml");
}

/// Asserts `result` failed with a message containing `needle`.
fn assert_refused<T: std::fmt::Debug>(result: eyre::Result<T>, needle: &str) {
    let e = result.expect_err("refused");
    assert!(e.to_string().contains(needle), "{e}");
}

#[test]
fn vendoring_writes_a_lock_that_checks_and_generates() {
    let dir = crate_with(CARGO);
    let locked = vendor(dir.path(), "kv", "0.1.2", &kv_abi()).unwrap();
    assert_eq!(locked.mode, "attach");
    let lock = fs::read_to_string(dir.path().join(LOCK_FILE)).unwrap();
    assert!(lock.contains("version = \"0.1.2\""), "{lock}");
    assert!(lock.contains("range = \"^0.1\""), "{lock}");
    assert_eq!(read_lock(dir.path()).unwrap(), [locked]);
    assert_eq!(check(dir.path()).unwrap().len(), 1);
    let code = module(dir.path()).unwrap();
    // `methods` limits the client to those.
    assert!(code.contains("pub fn get("), "{code}");
    assert!(!code.contains("pub fn set("), "{code}");
}

#[test]
fn a_drifted_abi_a_stray_lock_and_a_missing_one_are_refused() {
    let dir = crate_with(CARGO);
    assert_refused(check(dir.path()), "not locked");

    let _ = vendor(dir.path(), "kv", "0.1.0", &kv_abi()).unwrap();
    fs::write(abi_path(dir.path(), "kv"), b"{}").unwrap();
    assert_refused(check(dir.path()), "is not the ABI");

    set_cargo(dir.path(), "[package]\nname = \"x\"\nversion = \"0.1.0\"\n");
    assert_refused(check(dir.path()), "does not declare");
}

#[test]
fn a_changed_declaration_makes_the_lock_stale() {
    let dir = crate_with(CARGO);
    let _ = vendor(dir.path(), "kv", "0.1.0", &kv_abi()).unwrap();
    set_cargo(dir.path(), &CARGO.replace("^0.1", "^0.2"));
    assert_refused(check(dir.path()), "run `meroctl app uses update`");
}

#[test]
fn a_listed_method_the_release_lacks_and_a_bad_declaration_are_refused() {
    let dir = crate_with(&CARGO.replace("[\"get\"]", "[\"nope\"]"));
    assert_refused(
        vendor(dir.path(), "kv", "0.1.0", &kv_abi()),
        "does not have",
    );

    set_cargo(dir.path(), &CARGO.replace("attach", "borrow"));
    assert_refused(declared(dir.path()), "create or attach");

    set_cargo(dir.path(), &CARGO.replace("kv =", "Kv ="));
    assert_refused(declared(dir.path()), "a-z");
}
