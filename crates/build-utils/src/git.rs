//! The git source a binary was built from: `git describe` and the short commit hash.
//!
//! Every git call here is read-only. A build script must not write a file it names in
//! `cargo:rerun-if-changed`, or Cargo runs it again on its next command and recompiles
//! every crate above it (for `calimero-app-build`, all of `calimero-node`).

use std::error::Error;
use std::path::Path;

use crate::command::run;

/// Files in the git directory that change on a commit, checkout or staging, so a build
/// script that watches them reruns when the source it describes changes.
const WATCHED: [&str; 3] = ["HEAD", "logs/HEAD", "index"];

/// What `--version` prints beside the release.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GitInfo {
    /// `git describe --always --tags --match [0-9]*`, with `-modified` appended when a
    /// tracked file has uncommitted changes, e.g. `1.0.0-rc.40-12-gabc1234-modified`.
    pub(crate) describe: String,
    /// `git rev-parse --short HEAD`, e.g. `abc1234`.
    pub(crate) commit: String,
}

impl GitInfo {
    /// The git source of the checkout that contains `dir`, and a
    /// `cargo:rerun-if-changed` for each of its [`WATCHED`] files.
    pub(crate) fn of(dir: &Path) -> Result<Self, Box<dyn Error>> {
        let git = |args: &[&str]| run("git", args, dir);

        // `--git-dir` may print a path relative to `dir` (`.git`), which Cargo would
        // resolve against the wrong directory.
        let git_dir = dir.join(git(&["rev-parse", "--git-dir"])?);
        for file in WATCHED {
            if let Ok(path) = git_dir.join(file).canonicalize() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }

        // Not `describe --dirty`: it writes the index back when its stat data is stale
        // (a fresh checkout, files re-dated by a CI cache restore), and the index is
        // watched above. `status` with `--no-optional-locks` refreshes in memory only.
        let mut describe = git(&["describe", "--always", "--tags", "--match", "[0-9]*"])?;
        let changes = git(&[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=no",
        ])?;
        if !changes.is_empty() {
            describe.push_str("-modified");
        }

        Ok(Self {
            describe,
            commit: git(&["rev-parse", "--short", "HEAD"])?,
        })
    }

    /// [`GitInfo::of`], or `unknown` for both fields with a `cargo:warning` when `dir`
    /// is not in a git checkout (a source tarball), so the build still succeeds.
    pub(crate) fn of_or_unknown(dir: &Path) -> Self {
        Self::of(dir).unwrap_or_else(|err| {
            println!("cargo:warning=no git metadata, using `unknown`: {err}");
            Self {
                describe: "unknown".to_owned(),
                commit: "unknown".to_owned(),
            }
        })
    }
}

#[cfg(test)]
mod tests;
