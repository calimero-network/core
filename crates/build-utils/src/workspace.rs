//! Finding the workspace release version: `version` under
//! `[workspace.metadata.workspaces]` in the root `Cargo.toml`, the one place a release
//! is set ([RELEASING.md](https://github.com/calimero-network/core/blob/master/RELEASING.md)).

use std::fs;
use std::path::Path;
use std::path::PathBuf;

/// Walks up from `manifest_dir` to the first `Cargo.toml` that sets the release version
/// and returns it. Prints `cargo:rerun-if-changed` for that file, so a release bump
/// rebuilds the crate. `None` outside a workspace (a published crate tarball).
pub(crate) fn release_version(manifest_dir: &Path) -> Option<String> {
    let (version, manifest) = find_release_version(manifest_dir)?;
    println!("cargo:rerun-if-changed={}", manifest.display());
    Some(version)
}

/// The release version and the `Cargo.toml` it was read from, searching `dir` and then
/// each of its ancestors.
fn find_release_version(dir: &Path) -> Option<(String, PathBuf)> {
    dir.ancestors().find_map(|dir| {
        let manifest = dir.join("Cargo.toml");
        let content = fs::read_to_string(&manifest).ok()?;
        Some((parse_release_version(&content)?, manifest))
    })
}

/// `[workspace.metadata.workspaces].version` from a `Cargo.toml`'s text, if set and
/// non-empty.
fn parse_release_version(content: &str) -> Option<String> {
    let manifest: toml::Table = toml::from_str(content).ok()?;
    let version = manifest
        .get("workspace")?
        .get("metadata")?
        .get("workspaces")?
        .get("version")?
        .as_str()?
        .trim();
    (!version.is_empty()).then(|| version.to_owned())
}

#[cfg(test)]
mod tests;
