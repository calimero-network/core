//! The disk cache of compiled components: an artifact loads only under the key and name it
//! was written with, and the sweep deletes only what no engine will load again.

use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use calimero_app_engine_wasmtime::{CacheSweep, WasmtimeEngine};
use calimero_app_host::Engine;
use sha2::{Digest, Sha256};

use crate::common::{assert_ok, engine, guest};
use crate::fixture::{compute_engine, Fixture};

/// The cache files of `component`: its artifact and the check file beside it, sorted.
fn cache_files(dir: &Path, component: &[u8]) -> Vec<PathBuf> {
    let key = sha256_hex(component);
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&key) && !n.contains(".tmp-"))
        })
        .collect();
    files.sort();
    files
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Sets `path`'s modification time two hours back, past the sweep's grace.
fn age(path: &Path) {
    let then = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(then)
        .unwrap();
}

/// Writes `name` into `dir`, aged unless `fresh`.
fn plant_file(dir: &Path, name: &str, fresh: bool) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, b"leftover").unwrap();
    if !fresh {
        age(&path);
    }
    path
}

/// Writes `name` (and its `.mac`) into `dir` as a leftover artifact, aged unless `fresh`.
fn plant(dir: &Path, name: &str, fresh: bool) -> [PathBuf; 2] {
    [
        plant_file(dir, name, fresh),
        plant_file(dir, &format!("{name}.mac"), fresh),
    ]
}

#[test]
fn tampered_cache_is_recompiled() {
    let fx = Fixture::new();
    let component = guest("global_counter");
    let _ = fx.engine.prepare("gc", &component).expect("first prepare");

    let files = cache_files(fx.cache.path(), &component);
    assert_eq!(files.len(), 2, "{files:?}");
    let artifact = &files[0];
    assert_eq!(files[1], artifact.with_extension("cwasm.mac"), "{files:?}");

    let mut bytes = std::fs::read(artifact).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    std::fs::write(artifact, &bytes).unwrap();

    let app = fx.engine.prepare("gc", &component).expect("second prepare");
    assert_ok(&fx.call(&app, "bump", b""));
    assert_ne!(std::fs::read(artifact).unwrap(), bytes, "rewritten");
}

/// A party that can write the cache directory swaps in another component's compiled code,
/// with its own valid check file. The node must not load it.
#[test]
fn an_artifact_rewritten_with_its_check_file_is_not_loaded() {
    let fx = Fixture::new();
    let (counter, writer) = (guest("global_counter"), guest("view_writer"));
    let _ = fx.engine.prepare("gc", &counter).expect("prepare gc");
    let _ = fx.engine.prepare("vw", &writer).expect("prepare vw");
    let (from, to) = (
        cache_files(fx.cache.path(), &counter),
        cache_files(fx.cache.path(), &writer),
    );
    assert_eq!(from.len(), 2, "{from:?}");
    assert_eq!(to.len(), 2, "{to:?}");
    for (f, t) in from.iter().zip(&to) {
        std::fs::copy(f, t).unwrap();
    }
    let planted = std::fs::read(&to[0]).unwrap();

    let app = fx.engine.prepare("vw", &writer).expect("prepare vw again");
    let out = fx.call(&app, "put", b"");
    assert_ok(&out);
    assert_eq!(out.diff.len(), 1, "ran the planted component's code");
    assert_ne!(
        std::fs::read(&to[0]).unwrap(),
        planted,
        "recompiled and rewritten"
    );
}

/// An artifact authenticated under one key is not loaded under another: a node never
/// runs code compiled (or planted) without its storage key.
#[test]
fn artifacts_are_only_loaded_under_the_key_they_were_written_with() {
    let fx = Fixture::new();
    let component = guest("global_counter");
    let _ = fx.engine.prepare("gc", &component).expect("prepare");
    let files = cache_files(fx.cache.path(), &component);
    let mac = std::fs::read(&files[1]).unwrap();

    let other = WasmtimeEngine::new(fx.cache.path().to_path_buf(), &[6; 32]).expect("engine");
    let _ = other
        .prepare("gc", &component)
        .expect("prepare under another key");
    assert_ne!(
        std::fs::read(&files[1]).unwrap(),
        mac,
        "recompiled and re-signed"
    );
}

/// A wasmtime or engine-config change names every artifact anew: a new engine deletes the
/// old ones (once past the grace, so a process still writing one keeps it) and keeps its own.
#[test]
fn a_new_engine_deletes_artifacts_of_another_wasmtime_or_config() {
    let fx = Fixture::new();
    let dir = fx.cache.path();
    let component = guest("global_counter");
    let _ = fx.engine.prepare("gc", &component).expect("prepare");
    let own = cache_files(dir, &component);
    for p in &own {
        age(p);
    }
    let sha = sha256_hex(&component);
    // The previous wasmtime's artifact of another component, under this engine's own
    // config hash, so only the tag tells it apart.
    let own_name = own[0].file_name().unwrap().to_str().unwrap();
    let config_hash = own_name
        .strip_suffix(".cwasm")
        .and_then(|n| n.rsplit('-').next())
        .unwrap();
    assert_eq!(
        own_name,
        format!("{sha}-wasmtime51-{config_hash}.cwasm"),
        "artifacts are tagged with the wasmtime release line"
    );
    let other = |c: &str| c.repeat(32);
    let old_wasmtime = plant(
        dir,
        &format!("{}-wasmtime50-{config_hash}.cwasm", other("ef")),
        false,
    );
    let old_config = plant(
        dir,
        &format!("{}-wasmtime51-0123456789abcdef.cwasm", other("ab")),
        false,
    );
    let just_written = plant(
        dir,
        &format!("{}-wasmtime51-fedcba9876543210.cwasm", other("cd")),
        true,
    );
    let stray_temp = plant_file(
        dir,
        &format!("{sha}-wasmtime51-0123456789abcdef.tmp-1-0"),
        false,
    );
    let unrelated = plant_file(dir, "notes.txt", false);

    let restarted = engine(dir);
    for p in old_wasmtime.iter().chain(&old_config).chain([&stray_temp]) {
        assert!(!p.exists(), "{p:?} left behind");
    }
    for p in just_written.iter().chain(&own).chain([&unrelated]) {
        assert!(p.exists(), "{p:?} deleted");
    }
    let _ = restarted.prepare("gc", &component).expect("prepare again");
    assert_eq!(restarted.compiles(), 0, "loaded from the cache");
}

/// The node's sweep keeps the artifacts of the components it names and deletes the rest,
/// except one written within the grace (a release installed, no app made from it yet).
#[test]
fn sweeping_keeps_the_artifacts_of_live_components_only() {
    let fx = Fixture::new();
    let dir = fx.cache.path();
    let (live, dead, fresh) = (
        guest("global_counter"),
        guest("view_writer"),
        guest("clock_reader"),
    );
    for (name, component) in [("live", &live), ("dead", &dead)] {
        let _ = fx.engine.prepare(name, component).expect("prepare");
        for p in cache_files(dir, component) {
            age(&p);
        }
    }
    let _ = fx.engine.prepare("fresh", &fresh).expect("prepare");
    let live_sha = sha256_hex(&live);
    let swept = fx.engine.sweep_cache(|c| c == live_sha);
    assert_eq!(swept.files, 2, "{swept:?}");
    assert!(swept.bytes > 0, "{swept:?}");
    assert!(cache_files(dir, &dead).is_empty());
    assert_eq!(cache_files(dir, &live).len(), 2);
    assert_eq!(cache_files(dir, &fresh).len(), 2);

    let restarted = engine(dir);
    let _ = restarted.prepare("live", &live).expect("prepare live");
    assert_eq!(
        restarted.compiles(),
        0,
        "the live component loads from the cache"
    );
    let _ = restarted.prepare("dead", &dead).expect("prepare dead");
    assert_eq!(restarted.compiles(), 1, "a swept component compiles again");
}

/// A compute engine has no disk cache: its sweep deletes nothing.
#[test]
fn a_compute_engine_sweeps_nothing() {
    assert_eq!(
        compute_engine().sweep_cache(|_| false),
        CacheSweep::default()
    );
}
