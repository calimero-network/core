//! Release version strings: validation, tag prefixes and ordering.
//!
//! A release version reaches this crate from outside (a node names the release
//! it runs, an operator configures a KMS release), and ends up in a download
//! URL. So it is validated as `MAJOR.MINOR.PATCH[-pre][+build]` before use,
//! never escaped.

use std::cmp::Ordering;

use eyre::{bail, Result as EyreResult};

#[cfg(test)]
mod tests;

/// Normalise a release version, accepting it bare (`2.3.71`) or behind a tag
/// prefix (`mero-kms-v2.3.71` with `tag_prefix = "mero-kms-v"`).
///
/// Anything that is not semver-shaped is refused.
pub fn normalize_release_version(raw: &str, tag_prefix: &str) -> EyreResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("release version cannot be empty");
    }

    let version = trimmed.strip_prefix(tag_prefix).unwrap_or(trimmed);
    if !is_valid_release_version(version) {
        bail!("release version must be semver-like (e.g. 2.1.14 or 2.1.14-rc.1), got '{trimmed}'");
    }

    Ok(version.to_owned())
}

/// Order two release versions by semver precedence.
///
/// `MAJOR.MINOR.PATCH` compares numerically, a pre-release sorts before its
/// release (`2.3.72-rc.1 < 2.3.72`), pre-release identifiers compare
/// numerically when both are numbers, and build metadata is ignored.
///
/// Returns `None` when either side is not a valid version, so a caller cannot
/// mistake "cannot compare" for "older".
pub fn compare_release_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a_core, a_pre) = parse(a)?;
    let (b_core, b_pre) = parse(b)?;

    let ordering = a_core.cmp(&b_core).then_with(|| match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => compare_pre_release(a, b),
    });
    Some(ordering)
}

/// Whether `version` is `MAJOR.MINOR.PATCH` with an optional `-pre`/`+build`
/// suffix of URL-safe characters.
fn is_valid_release_version(version: &str) -> bool {
    let (core, suffix) = match version.split_once(['-', '+']) {
        Some((core, suffix)) => (core, Some(suffix)),
        None => (version, None),
    };

    let segments: Vec<&str> = core.split('.').collect();
    let core_ok = segments.len() == 3
        && segments
            .iter()
            .all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));

    let suffix_ok = suffix.is_none_or(|s| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    });

    core_ok && suffix_ok
}

/// Split a valid version into its numeric core and its pre-release part, with
/// build metadata dropped. `None` for an invalid version.
fn parse(version: &str) -> Option<([u64; 3], Option<&str>)> {
    if !is_valid_release_version(version) {
        return None;
    }
    let without_build = version.split('+').next().unwrap_or(version);
    let (core, pre) = match without_build.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (without_build, None),
    };

    let mut numbers = [0_u64; 3];
    for (slot, segment) in numbers.iter_mut().zip(core.split('.')) {
        // A segment too long for u64 still orders above every one that fits.
        *slot = segment.parse().unwrap_or(u64::MAX);
    }
    Some((numbers, pre))
}

/// Semver pre-release precedence: dot-separated identifiers left to right,
/// numbers numerically and below words, and a shorter list first on a tie.
fn compare_pre_release(a: &str, b: &str) -> Ordering {
    let mut a_ids = a.split('.');
    let mut b_ids = b.split('.');
    loop {
        let (x, y) = match (a_ids.next(), b_ids.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => (x, y),
        };
        let ordering = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
}
