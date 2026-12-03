//! Where a release lives on a registry: `package@version` to the artifact URL.
//!
//! The coordinates come from a caller, so they are the untrusted part of the
//! URL. Each must be one safe path segment; anything else is refused outright
//! rather than escaped, so no coordinate can walk out of the configured base.

use eyre::{bail, OptionExt};
use url::Url;

#[cfg(test)]
mod tests;

/// The registry's artifact route (`/artifacts/...`).
const PREFIX: &str = "artifacts";
/// Releases are distributed as signed `.mpk` bundles.
const EXTENSION: &str = "mpk";
/// Longest accepted package or version; bounds the URL a caller can build.
const MAX_COORD_LEN: usize = 128;

/// `{base}/artifacts/{package}/{version}/{package}-{version}.mpk`, the
/// registry's own layout. A path already on `base` is kept as a prefix.
pub(crate) fn url(base: &Url, package: &str, version: &str) -> eyre::Result<Url> {
    if !is_safe_coord(package) || !is_safe_coord(version) {
        bail!("registry coordinates {package}@{version} cannot address an artifact");
    }
    let mut url = base.clone();
    {
        let mut segments = url
            .path_segments_mut()
            .ok()
            .ok_or_eyre("registry base cannot address artifacts")?;
        // A base with a trailing slash would otherwise leave an empty segment.
        let _ = segments
            .pop_if_empty()
            .push(PREFIX)
            .push(package)
            .push(version)
            .push(&format!("{package}-{version}.{EXTENSION}"));
    }
    Ok(url)
}

/// Non-empty, at most [`MAX_COORD_LEN`] bytes of `[A-Za-z0-9._-]`, and neither
/// `.` nor anything containing `..`.
fn is_safe_coord(coord: &str) -> bool {
    !coord.is_empty()
        && coord.len() <= MAX_COORD_LEN
        && coord != "."
        && !coord.contains("..")
        && coord
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
