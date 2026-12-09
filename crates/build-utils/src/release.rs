//! Which release a build is, and how `--version` prints it.
//!
//! The release is a SemVer version: `1.0.0-rc.44` for a candidate, `1.0.0` for a
//! final. The binaries keep it as it is for every check that orders versions
//! (`CALIMERO_RELEASE_VERSION`), and print it with the cut as SemVer build metadata
//! (`CALIMERO_BUILD_VERSION`, `1.0.0+rc.44`): the same files are later promoted to the
//! plain tag `1.0.0`, and still say which cut they are.

/// The environment variable a release build sets to the name its cut was given
/// (`1.0.0-rc.45`), in place of the root `Cargo.toml`'s version.
pub(crate) const RELEASE_ENV: &str = "CALIMERO_RELEASE";

/// `version` split at its pre-release: `1.0.0-rc.44` is `("1.0.0", Some("rc.44"))`,
/// `1.0.0` is `("1.0.0", None)`. `None` when it is not `MAJOR.MINOR.PATCH`, optionally
/// followed by `-` and a pre-release.
pub(crate) fn split(version: &str) -> Option<(&str, Option<&str>)> {
    let (core, pre) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let numbers = core.split('.').collect::<Vec<_>>();
    let numeric = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if numbers.len() != 3 || !numbers.iter().all(numeric) {
        return None;
    }
    if let Some(pre) = pre {
        let identifier = |part: &str| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        if !pre.split('.').all(identifier) {
            return None;
        }
    }
    Some((core, pre))
}

/// How `--version` prints `release`: the pre-release becomes build metadata, so
/// `1.0.0-rc.44` prints as `1.0.0+rc.44` and `1.0.0` as itself. A version this cannot
/// split prints as it is.
pub(crate) fn build_version(release: &str) -> String {
    match split(release) {
        Some((core, Some(pre))) => format!("{core}+{pre}"),
        Some((core, None)) => core.to_owned(),
        None => release.to_owned(),
    }
}

/// The release a build is: `named`, the name a release build gave its cut
/// ([`RELEASE_ENV`]), or else `workspace`, the root `Cargo.toml`'s version.
///
/// A cut keeps the commit's `MAJOR.MINOR.PATCH` and only adds its counter, so `named`
/// must be a version with the same `MAJOR.MINOR.PATCH` as `workspace`.
pub(crate) fn resolve(workspace: &str, named: Option<&str>) -> Result<String, String> {
    let Some(named) = named.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(workspace.to_owned());
    };
    let Some((named_core, _)) = split(named) else {
        return Err(format!(
            "{RELEASE_ENV}={named} is not a release version like 1.0.0-rc.45"
        ));
    };
    let workspace_core = split(workspace).map_or(workspace, |(core, _)| core);
    if named_core != workspace_core {
        return Err(format!(
            "{RELEASE_ENV}={named} is not a cut of {workspace_core}, \
             the version in [workspace.metadata.workspaces] ({workspace})"
        ));
    }
    Ok(named.to_owned())
}

#[cfg(test)]
mod tests;
