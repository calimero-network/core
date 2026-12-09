//! Paths and import checks the integration tests share.

// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use calimero_app_wit::stubbed_imports;

/// The WASI patch the world names; Rust's std imports the one it was built with, and the
/// engine links any older 0.2 patch.
const WASI_PATCH: &str = "0.2.12";

/// `path`, relative to the repository root.
pub fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// One of this crate's test guests, `tests/guests/<name>`.
pub fn guest(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/guests")
        .join(name)
}

/// The target dir tests build into when they do not test the cache itself: one that
/// outlives the run (CI caches `target/tmp`), so a test runs the real `cargo build` without
/// compiling the SDK from nothing. Builds lock it, so tests share it safely.
pub fn shared_target() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("app-build-tests")
}

/// Asserts `imports` is not empty and each is in `allowed` or stubbed, never `wasi:sockets`.
pub fn assert_world_imports(label: &str, imports: &[String], allowed: &[&str]) {
    let known: BTreeSet<&str> = allowed.iter().chain(stubbed_imports()).copied().collect();
    assert!(!imports.is_empty(), "{label}: no imports");
    for import in imports {
        assert!(
            known.contains(pinned(import).as_str()),
            "{label}: unexpected import {import}"
        );
        assert!(!import.starts_with("wasi:sockets"), "{label}: {import}");
    }
}

/// `import` with its WASI patch set to the world's.
fn pinned(import: &str) -> String {
    match import
        .strip_prefix("wasi:")
        .and_then(|rest| rest.rsplit_once("@0.2."))
    {
        Some((iface, _)) => format!("wasi:{iface}@{WASI_PATCH}"),
        None => import.to_owned(),
    }
}
