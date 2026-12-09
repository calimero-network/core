//! Helpers for the `build.rs` scripts that stamp a release version and the git source
//! into a binary, so `--version` names the release rather than the `0.0.0` placeholder
//! every crate's own `Cargo.toml` carries.
//!
//! A build script calls one function:
//!
//! - [`emit_release_version`] sets `CALIMERO_RELEASE_VERSION` (`calimero-node`).
//! - [`emit_build_info`] sets that plus `CALIMERO_BUILD_DESCRIBE` and
//!   `CALIMERO_BUILD_COMMIT` (`meroctl`, `calimero-app-build`).
//!
//! The crate reads them with `env!("CALIMERO_RELEASE_VERSION")` and so on.
//!
//! Spec: [What has a version](https://calimero-network.github.io/core/operate/compatibility/#what-has-a-version).
//! Crate guide: [`crates/build-utils/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/build-utils/AGENTS.md).

use std::env;
use std::path::PathBuf;

mod command;
mod git;
mod workspace;

/// Sets `CALIMERO_RELEASE_VERSION` to the workspace release version.
///
/// Built from a published crate tarball there is no workspace to read, so it falls back
/// to `CARGO_PKG_VERSION` and says so with a `cargo:warning`.
pub fn emit_release_version() {
    let version = workspace::release_version(&manifest_dir()).unwrap_or_else(|| {
        let pkg_version = env::var("CARGO_PKG_VERSION").expect("Cargo sets CARGO_PKG_VERSION");
        println!(
            "cargo:warning=no [workspace.metadata.workspaces].version found; \
             using CARGO_PKG_VERSION={pkg_version}"
        );
        pkg_version
    });
    println!("cargo:rustc-env=CALIMERO_RELEASE_VERSION={version}");
}

/// Sets `CALIMERO_RELEASE_VERSION`, and beside it the source the binary was built from:
/// `CALIMERO_BUILD_DESCRIBE` (`git describe`, `-modified` for uncommitted changes) and
/// `CALIMERO_BUILD_COMMIT` (the short hash). Both are `unknown` outside a git checkout.
pub fn emit_build_info() {
    emit_release_version();
    let git = git::GitInfo::of_or_unknown(&manifest_dir());
    println!("cargo:rustc-env=CALIMERO_BUILD_DESCRIBE={}", git.describe);
    println!("cargo:rustc-env=CALIMERO_BUILD_COMMIT={}", git.commit);
}

/// The directory of the crate whose build script is running.
fn manifest_dir() -> PathBuf {
    env::var_os("CARGO_MANIFEST_DIR")
        .expect("Cargo sets CARGO_MANIFEST_DIR for a build script")
        .into()
}
