//! Reading an app's ABI from what a developer has at hand: the ABI JSON (or the node's
//! `GET /apps/{app}/abi` answer), a built component (`.wasm`), a bundle (`.mpk`), or a bundle's
//! unpacked `manifest.json` beside its artifacts.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use calimero_bundle::BundleManifest;
use eyre::{bail, eyre, Result as EyreResult, WrapErr};
use flate2::read::GzDecoder;
use serde_json::Value;

use crate::abi::AppAbi;

/// The most bytes read from one input file or one archive entry.
pub const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;

/// The custom section `#[app::logic]` writes the ABI into.
pub const ABI_SECTION: &str = "calimero:abi";

/// One ABI of an input: a multi-service bundle has one per service.
#[derive(Clone, Debug)]
pub struct Loaded {
    /// The service's name; `None` for a single-service bundle or a bare component or ABI.
    pub service: Option<String>,
    pub abi: AppAbi,
    /// The ABI JSON as read.
    pub json: Value,
    /// The bundle's package and app version, when it came from one.
    pub package: Option<String>,
    pub app_version: Option<String>,
}

/// Every ABI `path` holds.
pub fn load_path(path: &Path) -> EyreResult<Vec<Loaded>> {
    let bytes = read_capped(path)?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    load_bytes(&bytes, Some(base)).wrap_err_with(|| format!("reading {}", path.display()))
}

/// Every ABI `bytes` hold; `base` is where a `manifest.json`'s artifacts are.
pub fn load_bytes(bytes: &[u8], base: Option<&Path>) -> EyreResult<Vec<Loaded>> {
    if bytes.starts_with(b"\0asm") {
        return Ok(vec![loaded(None, wasm_abi(bytes)?)?]);
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return mpk(bytes);
    }
    let json: Value =
        serde_json::from_slice(bytes).map_err(|e| eyre!("not a component, bundle or JSON: {e}"))?;
    if json.get("package").is_some() && json.get("methods").is_none() {
        let Some(base) = base else {
            bail!("a manifest.json is read from a file, beside its artifacts");
        };
        let manifest: BundleManifest =
            serde_json::from_value(json).map_err(|e| eyre!("bad manifest.json: {e}"))?;
        return manifest_abis(&manifest, |path| read_capped(&base.join(path)));
    }
    Ok(vec![loaded(None, json)?])
}

/// The single ABI of `path`, or the one of `service` in a multi-service bundle.
pub fn load_one(path: &Path, service: Option<&str>) -> EyreResult<Loaded> {
    let all = load_path(path)?;
    pick(all, service).wrap_err_with(|| format!("reading {}", path.display()))
}

fn pick(mut all: Vec<Loaded>, service: Option<&str>) -> EyreResult<Loaded> {
    if let Some(service) = service {
        let names: Vec<String> = all.iter().filter_map(|l| l.service.clone()).collect();
        return all
            .into_iter()
            .find(|l| l.service.as_deref() == Some(service))
            .ok_or_else(|| eyre!("no service {service:?} (it has {names:?})"));
    }
    if all.len() != 1 {
        let names: Vec<String> = all.iter().filter_map(|l| l.service.clone()).collect();
        bail!("it has several services ({names:?}): name one with --service");
    }
    all.pop().ok_or_else(|| eyre!("no ABI"))
}

fn loaded(service: Option<String>, json: Value) -> EyreResult<Loaded> {
    Ok(Loaded {
        service,
        abi: AppAbi::from_json(&json)?,
        json,
        package: None,
        app_version: None,
    })
}

fn read_capped(path: &Path) -> EyreResult<Vec<u8>> {
    let file = fs::File::open(path).wrap_err_with(|| format!("opening {}", path.display()))?;
    let mut bytes = Vec::new();
    let _ = file.take(MAX_INPUT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        bail!("{} is over {MAX_INPUT_BYTES} bytes", path.display());
    }
    Ok(bytes)
}

/// The `calimero:abi` section of a component: its top level, where `meroctl app build` puts it,
/// or the core module inside, where a plain `cargo build` leaves it.
pub fn wasm_abi(bytes: &[u8]) -> EyreResult<Value> {
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        if let wasmparser::Payload::CustomSection(section) =
            payload.map_err(|e| eyre!("not a valid WebAssembly binary: {e}"))?
        {
            if section.name() == ABI_SECTION {
                return serde_json::from_slice(section.data())
                    .map_err(|e| eyre!("the {ABI_SECTION} section is not JSON: {e}"));
            }
        }
    }
    bail!("no {ABI_SECTION} section: build the app with calimero-sdk's #[app::logic]")
}

fn mpk(bytes: &[u8]) -> EyreResult<Vec<Loaded>> {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total = 0_u64;
    let mut archive = tar::Archive::new(GzDecoder::new(bytes));
    for entry in archive.entries()? {
        let entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.to_string_lossy().into_owned();
        let path = path.strip_prefix("./").unwrap_or(&path).to_owned();
        let mut data = Vec::new();
        let _ = entry.take(MAX_INPUT_BYTES + 1).read_to_end(&mut data)?;
        total += data.len() as u64;
        if data.len() as u64 > MAX_INPUT_BYTES || total > MAX_INPUT_BYTES {
            bail!("the bundle is over {MAX_INPUT_BYTES} bytes unpacked");
        }
        let _ = files.insert(path, data);
    }
    let manifest = files
        .get("manifest.json")
        .ok_or_else(|| eyre!("the bundle has no manifest.json"))?;
    let manifest: BundleManifest =
        serde_json::from_slice(manifest).map_err(|e| eyre!("bad manifest.json: {e}"))?;
    manifest_abis(&manifest, |path| {
        files
            .get(path.strip_prefix("./").unwrap_or(path))
            .cloned()
            .ok_or_else(|| eyre!("the bundle has no {path}"))
    })
}

fn manifest_abis(
    manifest: &BundleManifest,
    read: impl Fn(&str) -> EyreResult<Vec<u8>>,
) -> EyreResult<Vec<Loaded>> {
    let artifacts: Vec<_> = manifest
        .wasm_artifacts()
        .into_iter()
        .filter_map(|a| Some((a.name, a.wasm?)))
        .collect();
    if artifacts.is_empty() {
        bail!("the manifest names no wasm");
    }
    artifacts
        .iter()
        .map(|(name, artifact)| {
            let wasm = read(&artifact.path)?;
            let mut l = loaded(name.map(str::to_owned), wasm_abi(&wasm)?)?;
            l.package = Some(manifest.package.clone());
            l.app_version = Some(manifest.app_version.clone());
            Ok(l)
        })
        .collect()
}

#[cfg(test)]
mod tests;
