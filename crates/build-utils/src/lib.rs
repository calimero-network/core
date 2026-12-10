//! Helpers for the `build.rs` scripts that stamp a release version and the git source
//! into a binary, so `--version` names the release rather than the `0.0.0` placeholder
//! every crate's own `Cargo.toml` carries.
//!
//! A build script calls one function:
//!
//! - [`emit_release_version`] sets `CALIMERO_RELEASE_VERSION` and `CALIMERO_BUILD_VERSION`
//!   (`calimero-node`).
//! - [`emit_build_info`] sets those plus `CALIMERO_BUILD_DESCRIBE` and
//!   `CALIMERO_BUILD_COMMIT` (`meroctl`).
//!
//! The crate reads them with `env!("CALIMERO_RELEASE_VERSION")` and so on.
//!
//! Spec: [What has a version](https://calimero-network.github.io/core/operate/compatibility/#what-has-a-version).
//! Crate guide: [`crates/build-utils/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/build-utils/AGENTS.md).

use std::env;
use std::path::PathBuf;

mod command;
mod git;
mod release;
mod workspace;

/// Sets `CALIMERO_RELEASE_VERSION` to the release this build is, and
/// `CALIMERO_BUILD_VERSION` to how `--version` prints it.
///
/// The release is the workspace release version, unless a release build names its cut
/// in `CALIMERO_RELEASE` (`1.0.0-rc.45`, set by `release.yml`), which must be a cut of
/// that version's `MAJOR.MINOR.PATCH`. `CALIMERO_BUILD_VERSION` carries the cut as
/// SemVer build metadata: `1.0.0+rc.45`.
///
/// Built from a published crate tarball there is no workspace to read, so it falls back
/// to `CARGO_PKG_VERSION` and says so with a `cargo:warning`.
///
/// # Panics
///
/// When `CALIMERO_RELEASE` is set to something that is not a cut of the workspace
/// version: a release build must never stamp a binary with a release it is not.
pub fn emit_release_version() {
    let workspace = workspace::release_version(&manifest_dir()).unwrap_or_else(|| {
        let pkg_version = env::var("CARGO_PKG_VERSION").expect("Cargo sets CARGO_PKG_VERSION");
        println!(
            "cargo:warning=no [workspace.metadata.workspaces].version found; \
             using CARGO_PKG_VERSION={pkg_version}"
        );
        pkg_version
    });
    println!("cargo:rerun-if-env-changed={}", release::RELEASE_ENV);
    let named = env::var(release::RELEASE_ENV).ok();
    let version = release::resolve(&workspace, named.as_deref()).unwrap_or_else(|e| panic!("{e}"));
    println!("cargo:rustc-env=CALIMERO_RELEASE_VERSION={version}");
    println!(
        "cargo:rustc-env=CALIMERO_BUILD_VERSION={}",
        release::build_version(&version)
    );
}

/// Sets `CALIMERO_RELEASE_VERSION` and `CALIMERO_BUILD_VERSION`
/// ([`emit_release_version`]), and beside them the source the binary was built from:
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
