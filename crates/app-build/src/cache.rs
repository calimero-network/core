//! A content-addressed cache of built components, safe to share across processes.
//!
//! ```text
//! <cache_dir>/
//! ├── <crate>-<key>.wasm               the app component
//! ├── <crate>-<key>.compute.wasm       the compute component (written first, when there is one)
//! └── target/
//!     ├── <crate>.build.lock           held while <crate> builds on a miss
//!     └── shared/                      the one cargo target dir for every crate
//! ```
//!
//! A hit only reads files. A miss takes the crate's lock, computes the key again and looks
//! again (another process may have built it meanwhile), then builds and writes each file
//! beside its name before renaming it into place, so a reader never sees half a file.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use eyre::{bail, ensure, eyre, Result as EyreResult};
use sha2::{Digest, Sha256};

use crate::commons::{lock_exclusive, missing_tool};
use crate::component::{build_components, Built, BuiltApp};

/// Raised when the build's post-processing changes behaviour without its source text
/// changing; the source is hashed too ([`BUILD_SOURCES`]).
const POST_PROCESSING_VERSION: u32 = 2;

/// The source of every module that decides a component's bytes, hashed into the key.
const BUILD_SOURCES: &[&str] = &[
    include_str!("at_build.rs"),
    include_str!("cargo.rs"),
    include_str!("component.rs"),
    include_str!("snapshot.rs"),
    include_str!("wasm.rs"),
];

/// The crates every guest in this repository builds against, relative to `crates/`.
const REPO_SDK_CRATES: [&str; 3] = ["sdk", "sdk-macros", "app-wit"];

/// An app's components as the cache keeps them.
#[derive(Clone, Debug)]
pub struct CachedApp {
    pub app: Vec<u8>,
    pub compute: Option<Vec<u8>>,
}

/// [`build_components_cached`]'s app component alone.
pub fn build_component_cached(
    crate_dir: &Path,
    also_hash: &[&Path],
    cache_dir: &Path,
) -> EyreResult<Vec<u8>> {
    Ok(build_components_cached(crate_dir, also_hash, cache_dir)?.app)
}

/// Builds `crate_dir` like [`build_components`], reusing a result cached under `cache_dir`.
///
/// `also_hash` are the guest's path dependencies outside its own directory (the SDK crates):
/// an edit to one must rebuild the guest, so [`cache_key`] hashes them too.
pub fn build_components_cached(
    crate_dir: &Path,
    also_hash: &[&Path],
    cache_dir: &Path,
) -> EyreResult<CachedApp> {
    let entry = Entry::new(crate_dir, cache_dir)?;
    if let Some(hit) = entry.read(&cache_key(crate_dir, also_hash)?) {
        return Ok(hit);
    }

    // The guests share most of their dependencies (the SDK, wit-bindgen, serde), which one
    // target dir compiles once rather than once per crate.
    let target_dir = cache_dir.join("target").join("shared");
    fs::create_dir_all(&target_dir)?;
    let _lock = lock_exclusive(&entry.lock_path())?;
    // The first build may have changed what the key hashes (a `Cargo.lock`).
    let key = cache_key(crate_dir, also_hash)?;
    if let Some(hit) = entry.read(&key) {
        return Ok(hit);
    }

    let built = build_components(crate_dir, &target_dir)?;
    // The compute file goes first, so an app file that exists says the compute one is final.
    if let Some(compute) = &built.compute {
        entry.write(&key, Part::Compute, &compute.component)?;
    }
    entry.write(&key, Part::App, &built.app.component)?;
    Ok(CachedApp {
        app: built.app.component,
        compute: built.compute.map(|c| c.component),
    })
}

/// The guest crate at `crate_dir` (in this repository) built through the repository's one
/// component cache, `target/app-components` (under `CARGO_TARGET_DIR` when set), for tests.
///
/// Every test binary that builds a guest goes through it, so a guest compiles once per tree,
/// by whichever process gets there first. The key hashes the SDK, its macros and the WIT,
/// every path a guest here reaches outside its own directory.
pub fn build_in_repo_cache(crate_dir: &Path) -> EyreResult<BuiltApp> {
    build_in_repo_cache_with(crate_dir, &[])
}

/// [`build_in_repo_cache`] for a guest with path dependencies beyond the SDK (`path_deps`,
/// the crate a test guest exercises), which the key then hashes too.
pub fn build_in_repo_cache_with(crate_dir: &Path, path_deps: &[&Path]) -> EyreResult<BuiltApp> {
    let cached = build_bytes_in_repo_cache_with(crate_dir, path_deps)?;
    Ok(BuiltApp {
        app: Built::from_component(cached.app)?,
        compute: cached.compute.map(Built::from_component).transpose()?,
    })
}

/// [`build_in_repo_cache`] as the cache keeps it: the components' bytes, without reading
/// their ABI back. `crate_dir` is absolute, or relative to the repository root.
pub fn build_bytes_in_repo_cache(crate_dir: &Path) -> EyreResult<CachedApp> {
    build_bytes_in_repo_cache_with(crate_dir, &[])
}

fn build_bytes_in_repo_cache_with(crate_dir: &Path, path_deps: &[&Path]) -> EyreResult<CachedApp> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sdk = REPO_SDK_CRATES.map(|c| root.join("crates").join(c));
    let also: Vec<&Path> = sdk
        .iter()
        .map(PathBuf::as_path)
        .chain(path_deps.iter().copied())
        .collect();
    let target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    build_components_cached(&root.join(crate_dir), &also, &target.join("app-components"))
}

/// The first 16 hex digits of a SHA-256 over everything that decides the built component:
///
/// - every file under `crate_dir` and under each of `also_hash`, skipping `target/`
///   directories, as (path relative to its root, length, bytes), so `Cargo.toml`,
///   `Cargo.lock` and `src/` all count, but not where the tree sits;
/// - the nearest `rust-toolchain.toml` / `rust-toolchain` at or above `crate_dir`;
/// - `rustc -V` run in `crate_dir` (the toolchain that builds the guest);
/// - this crate's version, `POST_PROCESSING_VERSION` and its build sources.
pub fn cache_key(crate_dir: &Path, also_hash: &[&Path]) -> EyreResult<String> {
    let mut hasher = Sha256::new();
    let mut part = |label: &str, bytes: &[u8]| {
        for field in [label.as_bytes(), bytes] {
            hasher.update((field.len() as u64).to_be_bytes());
            hasher.update(field);
        }
    };
    for (i, root) in std::iter::once(&crate_dir).chain(also_hash).enumerate() {
        for file in files_under(root)? {
            // A file another process removed while this walked (a temp file) is not part
            // of the tree.
            let bytes = match fs::read(&file) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => bail!("{}: {e}", file.display()),
            };
            let rel = file.strip_prefix(root).unwrap_or(&file);
            part(&format!("{i}:{}", rel.to_string_lossy()), &bytes);
        }
    }
    part(
        "toolchain-file",
        &toolchain_file(crate_dir).unwrap_or_default(),
    );
    part("rustc", &rustc_version(crate_dir)?);
    part("app-build-version", env!("CARGO_PKG_VERSION").as_bytes());
    part("post-processing", &POST_PROCESSING_VERSION.to_be_bytes());
    for source in BUILD_SOURCES {
        part("app-build-source", source.as_bytes());
    }
    let digest = hasher.finalize();
    Ok(digest.iter().take(8).map(|b| format!("{b:02x}")).collect())
}

/// Which of an app's components a cache file holds.
#[derive(Clone, Copy)]
enum Part {
    App,
    Compute,
}

impl Part {
    fn extension(self) -> &'static str {
        match self {
            Self::App => "wasm",
            Self::Compute => "compute.wasm",
        }
    }
}

/// One crate's files in the cache.
struct Entry<'a> {
    name: &'a str,
    cache_dir: &'a Path,
}

impl<'a> Entry<'a> {
    fn new(crate_dir: &'a Path, cache_dir: &'a Path) -> EyreResult<Self> {
        let name = crate_dir
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| eyre!("{} has no name", crate_dir.display()))?;
        Ok(Self { name, cache_dir })
    }

    fn path(&self, key: &str, part: Part) -> PathBuf {
        let (name, ext) = (self.name, part.extension());
        self.cache_dir.join(format!("{name}-{key}.{ext}"))
    }

    fn lock_path(&self) -> PathBuf {
        let name = self.name;
        self.cache_dir
            .join("target")
            .join(format!("{name}.build.lock"))
    }

    /// The cached components under `key`, when the app one is there.
    fn read(&self, key: &str) -> Option<CachedApp> {
        Some(CachedApp {
            app: fs::read(self.path(key, Part::App)).ok()?,
            compute: fs::read(self.path(key, Part::Compute)).ok(),
        })
    }

    /// Writes beside the final name, then renames: a reader never sees half a file.
    fn write(&self, key: &str, part: Part, bytes: &[u8]) -> EyreResult<()> {
        let name = self.name;
        let tmp = self
            .cache_dir
            .join(format!("{name}-{key}.{}.tmp", std::process::id()));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, self.path(key, part))?;
        Ok(())
    }
}

/// Every file under `dir`, sorted (none when it does not exist), skipping `target/`.
fn files_under(dir: &Path) -> EyreResult<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_files(dir, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> EyreResult<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => bail!("{}: {e}", dir.display()),
    };
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => bail!("{}: {e}", dir.display()),
        };
        if !path.is_dir() {
            out.push(path);
        } else if path.file_name().is_none_or(|n| n != "target") {
            collect_files(&path, out)?;
        }
    }
    Ok(())
}

/// The nearest `rust-toolchain.toml` or `rust-toolchain` at or above `crate_dir`.
fn toolchain_file(crate_dir: &Path) -> Option<Vec<u8>> {
    crate_dir
        .canonicalize()
        .unwrap_or_else(|_| crate_dir.to_path_buf())
        .ancestors()
        .flat_map(|d| ["rust-toolchain.toml", "rust-toolchain"].map(|n| d.join(n)))
        .find_map(|f| fs::read(f).ok())
}

/// `rustc -V` as run in `crate_dir`, where a toolchain file picks the compiler.
fn rustc_version(crate_dir: &Path) -> EyreResult<Vec<u8>> {
    let rustc = Command::new("rustc")
        .arg("-V")
        .current_dir(crate_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| missing_tool("rustc", e))?;
    ensure!(rustc.status.success(), "rustc -V failed ({})", rustc.status);
    Ok(rustc.stdout)
}
