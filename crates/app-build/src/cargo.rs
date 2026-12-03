//! Running `cargo build` for a guest crate and finding the `.wasm` it produced.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use eyre::{bail, eyre, Result as EyreResult};
use serde_json::Value;

use crate::commons::missing_tool;

#[cfg(test)]
mod tests;

/// The target an app component is built for.
pub const TARGET: &str = "wasm32-wasip2";

/// The `--cfg` that selects the compute world in the SDK and its macros.
const COMPUTE_CFG: &str = "calimero_compute";

/// Which of an app's two components a build makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flavor {
    /// The component replicas run.
    App,
    /// The component job nodes run: the same crate under `--cfg calimero_compute`.
    Compute,
}

/// Runs `cargo build --release --target wasm32-wasip2` in `crate_dir` and returns the path
/// of the `.wasm` the crate itself produced.
pub(crate) fn build_wasm(
    crate_dir: &Path,
    target_dir: &Path,
    flavor: Flavor,
) -> EyreResult<PathBuf> {
    let output = command(crate_dir, target_dir, flavor)?
        .output()
        .map_err(|e| missing_tool("cargo", e))?;
    if !output.status.success() {
        bail!(
            "cargo build failed ({}):\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let manifest = crate_dir.join("Cargo.toml").canonicalize()?;
    wasm_artifact(&String::from_utf8_lossy(&output.stdout), &manifest)
        .ok_or_else(|| eyre!("{} produced no .wasm artifact", crate_dir.display()))
}

/// The `cargo build` command for `crate_dir`.
///
/// Cargo runs inside `crate_dir`, so a relative `target_dir` (relative to the caller's
/// directory) is made absolute first; passed as is, it would land under the crate
/// (`<crate>/<crate>/target`).
fn command(crate_dir: &Path, target_dir: &Path, flavor: Flavor) -> EyreResult<Command> {
    let mut cargo = Command::new("cargo");
    let _ = cargo
        .args(["build", "--release", "--target", TARGET])
        .args(["--message-format", "json-render-diagnostics"])
        .arg("--target-dir")
        .arg(std::path::absolute(target_dir)?)
        .current_dir(crate_dir)
        .stdin(Stdio::null());
    if flavor == Flavor::Compute {
        let _ = cargo.env("CARGO_ENCODED_RUSTFLAGS", compute_rustflags());
    }
    Ok(cargo)
}

/// The rustflags cargo would use (`CARGO_ENCODED_RUSTFLAGS`, else `RUSTFLAGS`) plus
/// `--cfg calimero_compute`, encoded for `CARGO_ENCODED_RUSTFLAGS` (separated by `0x1f`).
fn compute_rustflags() -> String {
    let mut flags: Vec<String> = match (
        std::env::var("CARGO_ENCODED_RUSTFLAGS"),
        std::env::var("RUSTFLAGS"),
    ) {
        (Ok(encoded), _) => encoded.split('\x1f').map(str::to_owned).collect(),
        (Err(_), Ok(plain)) => plain.split_whitespace().map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    flags.retain(|flag| !flag.is_empty());
    flags.extend(["--cfg".to_owned(), COMPUTE_CFG.to_owned()]);
    flags.join("\x1f")
}

/// The `.wasm` among cargo's JSON messages whose package is `manifest`. A `cdylib`
/// dependency emits a `.wasm` too, so the package matters, not just the extension.
fn wasm_artifact(messages: &str, manifest: &Path) -> Option<PathBuf> {
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|msg| msg["reason"] == "compiler-artifact")
        .filter(|msg| {
            msg["manifest_path"]
                .as_str()
                .and_then(|path| Path::new(path).canonicalize().ok())
                .is_some_and(|path| path == manifest)
        })
        .filter_map(|msg| msg["filenames"].as_array().cloned())
        .flatten()
        .filter_map(|name| name.as_str().map(PathBuf::from))
        .find(|name| name.extension().is_some_and(|ext| ext == "wasm"))
}
