//! The apps an app's release `uses`, from its crate: the declarations
//! (`[package.metadata.calimero.uses]` in `Cargo.toml`), the lock that pins each to a release
//! (`calimero.lock`) and that release's vendored ABI (`calimero/abi/<name>.json`), checked
//! against each other, and the typed clients generated from them
//! (`calimero_app_abi::codegen::rust`).
//!
//! An app's `build.rs` is one line, and its code brings the clients in with `app::uses!()`:
//!
//! ```ignore
//! // build.rs
//! fn main() {
//!     calimero_app_build::uses::build();
//! }
//! // src/lib.rs
//! app::uses!();
//! // .. uses::calendar()?.add_event(&title, &at, None).await?;
//! ```
//!
//! `meroctl app uses update` writes the lock and the vendored ABI ([`vendor`]), after checking
//! the release is inside the declared range; `meroctl app uses check` and every build check
//! that the three agree ([`check`]), and `meroctl app pack` packs them into the manifest.
//!
//! ```text
//! Cargo.toml  [package.metadata.calimero.uses]   declared()   what the app asks for
//! calimero.lock  [[uses]]                        read_lock()  the release each is pinned to
//! calimero/abi/<name>.json                       vendor()     that release's ABI, hashed in the lock
//!        └──────────── check() ──────────▶ Reference ──▶ module() ──▶ $OUT_DIR/uses.rs
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use calimero_app_abi::codegen::rust::{uses_module, Use};
use calimero_app_abi::AppAbi;
use calimero_bundle::is_use_name;
use eyre::{bail, eyre, Result as EyreResult, WrapErr};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::commons::{read_toml, write_file};

/// The lock, beside the crate's `Cargo.toml`.
pub const LOCK_FILE: &str = "calimero.lock";
/// Where each reference's ABI is vendored, as `<name>.json`.
pub const ABI_DIR: &str = "calimero/abi";
/// What `build.rs` writes into `OUT_DIR`.
pub const OUT_FILE: &str = "uses.rs";

/// How to fix a lock that disagrees with the declarations or the vendored ABIs.
const RUN_UPDATE: &str = "run `meroctl app uses update`";
/// The keys a declaration takes.
const DECLARED_KEYS: [&str; 4] = ["package", "range", "mode", "methods"];

/// One reference, as `[package.metadata.calimero.uses]` declares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub package: String,
    /// A semver requirement (`^0.1`).
    pub range: String,
    /// `create` (made with each instance) or `attach` (the owner links one).
    pub mode: String,
    /// The methods the app calls as the person it serves, once they grant it.
    pub methods: Vec<String>,
}

/// One reference, as `calimero.lock` pins it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    pub name: String,
    pub package: String,
    /// The release whose ABI is vendored.
    pub version: String,
    /// The range the lock was made for: a changed declaration shows as a stale lock.
    pub range: String,
    pub mode: String,
    /// `sha256:<hex>` of the vendored ABI file.
    pub abi: String,
}

/// A reference with its lock entry and vendored ABI, checked against each other.
#[derive(Clone, Debug)]
pub struct Reference {
    pub name: String,
    pub declared: Declared,
    pub locked: Locked,
    pub abi: AppAbi,
}

/// The `uses` table of the crate at `dir`; empty when it declares none.
pub fn declared(dir: &Path) -> EyreResult<BTreeMap<String, Declared>> {
    let doc = read_toml(&dir.join("Cargo.toml"))?;
    let Some(table) = doc
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.get("calimero"))
        .and_then(|c| c.get("uses"))
    else {
        return Ok(BTreeMap::new());
    };
    let table = table
        .as_table()
        .ok_or_else(|| eyre!("[package.metadata.calimero.uses] is not a table"))?;
    let mut out = BTreeMap::new();
    for (name, entry) in table {
        if !is_use_name(name) {
            bail!("uses.{name}: a reference's name is a-z, 0-9 and _, starting with a letter");
        }
        let entry = entry
            .as_table()
            .ok_or_else(|| eyre!("uses.{name}: takes {{ package, range, mode, methods }}"))?;
        if let Some(unknown) = entry.keys().find(|k| !DECLARED_KEYS.contains(&k.as_str())) {
            bail!("uses.{name}: unknown key {unknown} (package, range, mode, methods)");
        }
        let text = |key: &str| entry.get(key).and_then(toml::Value::as_str);
        let mode = text("mode").unwrap_or("create").to_owned();
        if mode != "create" && mode != "attach" {
            bail!("uses.{name}: mode is create or attach, not {mode}");
        }
        let methods = match entry.get("methods") {
            None => Vec::new(),
            Some(m) => m
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .map(|m| m.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| eyre!("uses.{name}: methods is a list of method names"))?,
        };
        let required = |key: &str| {
            text(key)
                .map(str::to_owned)
                .ok_or_else(|| eyre!("uses.{name}: no {key}"))
        };
        let declared = Declared {
            package: required("package")?,
            range: required("range")?,
            mode,
            methods,
        };
        let _ = out.insert(name.clone(), declared);
    }
    Ok(out)
}

/// The entries of the crate's `calimero.lock`; empty when it has none.
pub fn read_lock(dir: &Path) -> EyreResult<Vec<Locked>> {
    let path = dir.join(LOCK_FILE);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let doc = read_toml(&path)?;
    let Some(entries) = doc.get("uses") else {
        return Ok(Vec::new());
    };
    entries
        .as_array()
        .ok_or_else(|| eyre!("{}: uses is not a list", path.display()))?
        .iter()
        .map(|e| {
            let field = |key: &str| {
                e.get(key)
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| eyre!("{}: an entry has no {key}", path.display()))
            };
            Ok(Locked {
                name: field("name")?,
                package: field("package")?,
                version: field("version")?,
                // A lock written before ranges were recorded reads as stale.
                range: field("range").unwrap_or_default(),
                mode: field("mode")?,
                abi: field("abi")?,
            })
        })
        .collect()
}

fn write_lock(dir: &Path, mut entries: Vec<Locked>) -> EyreResult<()> {
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let mut text = String::from("# Written by `meroctl app uses update`; do not edit by hand.\n");
    for l in &entries {
        let _ = write!(text, "\n[[uses]]\n");
        for (key, value) in [
            ("name", &l.name),
            ("package", &l.package),
            ("version", &l.version),
            ("range", &l.range),
            ("mode", &l.mode),
            ("abi", &l.abi),
        ] {
            let _ = writeln!(text, "{key} = {}", toml::Value::String(value.clone()));
        }
    }
    write_file(&dir.join(LOCK_FILE), text)
}

/// Where the ABI of reference `name` is vendored.
#[must_use]
pub fn abi_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(ABI_DIR).join(format!("{name}.json"))
}

/// `sha256:<hex>` of `bytes`, as the lock and the signed manifest name a vendored ABI.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    let mut out = String::from("sha256:");
    for b in Sha256::digest(bytes) {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Pins reference `name` to release `version` of its package, whose ABI is `abi`: writes the
/// ABI to `calimero/abi/<name>.json` and the reference's entry in `calimero.lock`. The caller
/// has checked that `version` is a release of the declared package inside the declared range
/// (`meroctl app uses update` does).
pub fn vendor(dir: &Path, name: &str, version: &str, abi: &Value) -> EyreResult<Locked> {
    let decls = declared(dir)?;
    let d = decls
        .get(name)
        .ok_or_else(|| eyre!("{name} is not in [package.metadata.calimero.uses]"))?;
    let parsed = AppAbi::from_json(abi).wrap_err_with(|| format!("{name}: the ABI"))?;
    require_methods(name, d, version, &parsed)?;
    let mut bytes = serde_json::to_vec_pretty(abi)?;
    bytes.push(b'\n');
    let path = abi_path(dir, name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).wrap_err_with(|| format!("creating {}", parent.display()))?;
    }
    write_file(&path, &bytes)?;
    let locked = Locked {
        name: name.to_owned(),
        package: d.package.clone(),
        version: version.to_owned(),
        range: d.range.clone(),
        mode: d.mode.clone(),
        abi: digest(&bytes),
    };
    let mut entries: Vec<Locked> = read_lock(dir)?
        .into_iter()
        .filter(|l| l.name != name)
        .collect();
    entries.push(locked.clone());
    write_lock(dir, entries)?;
    Ok(locked)
}

/// Every declared reference with its lock entry and vendored ABI: package, range and mode as
/// declared, the ABI as the lock hashed it, every listed method in it, and nothing locked
/// that is not declared. Whether the version is inside the range is `meroctl`'s check
/// (`app uses update|check`, `app pack`), which knows semver.
pub fn check(dir: &Path) -> EyreResult<Vec<Reference>> {
    let decls = declared(dir)?;
    let lock = read_lock(dir)?;
    if let Some(stray) = lock.iter().find(|l| !decls.contains_key(&l.name)) {
        bail!(
            "{LOCK_FILE} pins {}, which [package.metadata.calimero.uses] does not declare: {RUN_UPDATE}",
            stray.name
        );
    }
    let mut out = Vec::new();
    for (name, d) in decls {
        let l = lock
            .iter()
            .find(|l| l.name == name)
            .ok_or_else(|| eyre!("uses.{name} is declared but not locked: {RUN_UPDATE}"))?
            .clone();
        if l.package != d.package || l.range != d.range || l.mode != d.mode {
            bail!(
                "{LOCK_FILE} pins {name} as {} {} ({}) but Cargo.toml declares {} {} ({}): {RUN_UPDATE}",
                l.package, l.range, l.mode, d.package, d.range, d.mode
            );
        }
        let path = abi_path(dir, &name);
        let reading = || format!("reading {}", path.display());
        let bytes = fs::read(&path).wrap_err_with(reading)?;
        if digest(&bytes) != l.abi {
            bail!(
                "{} is not the ABI {LOCK_FILE} pins for {name} ({}): {RUN_UPDATE}",
                path.display(),
                l.abi
            );
        }
        let json: Value = serde_json::from_slice(&bytes).wrap_err_with(reading)?;
        let abi = AppAbi::from_json(&json).wrap_err_with(reading)?;
        require_methods(&name, &d, &l.version, &abi)?;
        out.push(Reference {
            name,
            declared: d,
            locked: l,
            abi,
        });
    }
    Ok(out)
}

/// Refuses a method the declaration lists that release `version`'s ABI lacks.
fn require_methods(name: &str, d: &Declared, version: &str, abi: &AppAbi) -> EyreResult<()> {
    match d.methods.iter().find(|m| !abi.methods.contains_key(*m)) {
        Some(missing) => bail!(
            "uses.{name} lists method {missing}, which {} {version} does not have",
            d.package
        ),
        None => Ok(()),
    }
}

/// The `uses` module of the crate at `dir`, after [`check`].
pub fn module(dir: &Path) -> EyreResult<String> {
    let refs = check(dir)?;
    let uses: Vec<(Use<'_>, &AppAbi)> = refs
        .iter()
        .map(|r| {
            (
                Use {
                    name: &r.name,
                    package: &r.locked.package,
                    version: &r.locked.version,
                    range: &r.locked.range,
                    mode: &r.locked.mode,
                    methods: &r.declared.methods,
                },
                &r.abi,
            )
        })
        .collect();
    uses_module(&uses)
}

/// An app's whole `build.rs`: [`generate`], failing the build with what to fix (a build
/// script reports an error by panicking).
pub fn build() {
    if let Err(e) = generate() {
        panic!("{e:#}");
    }
}

/// For an app's `build.rs`: checks the crate's references (`CARGO_MANIFEST_DIR`) and writes
/// the `uses` module to `$OUT_DIR/uses.rs`, rebuilt when `Cargo.toml`, the lock or a vendored
/// ABI changes.
pub fn generate() -> EyreResult<()> {
    let dir = build_script_dir("CARGO_MANIFEST_DIR")?;
    let out = build_script_dir("OUT_DIR")?;
    println!("cargo::rerun-if-changed=Cargo.toml");
    println!("cargo::rerun-if-changed={LOCK_FILE}");
    println!("cargo::rerun-if-changed={ABI_DIR}");
    write_file(&out.join(OUT_FILE), module(&dir)?)
}

/// A directory cargo names to a build script in the environment variable `var`.
fn build_script_dir(var: &str) -> EyreResult<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .ok_or_else(|| eyre!("{var} is not set: call this from build.rs"))
}
