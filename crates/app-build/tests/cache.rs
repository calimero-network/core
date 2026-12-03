//! The component cache: what its key hashes, and what an entry keeps.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use calimero_app_build::{build_components_cached, cache_key};

use common::{guest, repo};

/// A minimal crate at `root/guest`.
fn crate_copy(root: &Path) -> PathBuf {
    let dir = root.join("guest");
    fs::create_dir_all(dir.join("src")).expect("create the crate");
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"g\"\n").expect("write Cargo.toml");
    fs::write(dir.join("src/lib.rs"), "// a\n").expect("write lib.rs");
    dir
}

#[test]
fn a_hashed_cargo_toml_changes_the_key_and_target_does_not() {
    let tmp = tempfile::tempdir().unwrap();
    let guest = crate_copy(&tmp.path().join("one"));
    let dep = crate_copy(&tmp.path().join("two"));
    let base = cache_key(&guest, &[&dep]).unwrap();
    assert_eq!(base, cache_key(&guest, &[&dep]).unwrap());

    // The same tree elsewhere has the same key (paths are relative to their roots).
    let guest2 = crate_copy(&tmp.path().join("three"));
    assert_eq!(base, cache_key(&guest2, &[&dep]).unwrap());

    // An unrelated file under target/ does not move it.
    fs::create_dir_all(dep.join("target/debug")).unwrap();
    fs::write(dep.join("target/debug/junk"), "x").unwrap();
    assert_eq!(base, cache_key(&guest, &[&dep]).unwrap());

    // One byte in a dependency's Cargo.toml does.
    fs::write(dep.join("Cargo.toml"), "[package]\nname = \"h\"\n").unwrap();
    assert_ne!(base, cache_key(&guest, &[&dep]).unwrap());

    // So does one byte in the guest's own sources.
    let dep_key = cache_key(&guest, &[&dep]).unwrap();
    fs::write(guest.join("src/lib.rs"), "// b\n").unwrap();
    assert_ne!(dep_key, cache_key(&guest, &[&dep]).unwrap());
}

/// A fresh cache dir, since an empty cache is what this tests.
#[test]
fn the_cache_keeps_both_components_and_whether_there_is_a_compute_one() {
    let cache = tempfile::tempdir().expect("tempdir");
    let sdk = ["crates/sdk", "crates/sdk-macros", "crates/app-wit"].map(repo);
    let also = sdk.each_ref().map(PathBuf::as_path);

    let fixture = repo("apps/fixture-compute");
    let first = build_components_cached(&fixture, &also, cache.path()).expect("build");
    let compute = first.compute.clone().expect("a compute component");
    assert_ne!(first.app, compute);
    let again = build_components_cached(&fixture, &also, cache.path()).expect("cached");
    assert_eq!((again.app, again.compute), (first.app, Some(compute)));

    let echo = guest("echo");
    let plain = build_components_cached(&echo, &[], cache.path()).expect("build");
    assert!(plain.compute.is_none());
    let plain_again = build_components_cached(&echo, &[], cache.path()).expect("cached");
    assert!(plain_again.compute.is_none());
}
