//! The manifest's `uses`: the other apps a release calls, by the name its code knows each by.
//!
//! Each reference names a package, a semver range its releases must meet, the release the app
//! was built against and that release's ABI digest (`calimero.lock`), and the methods it calls
//! as the person its run serves. [`BundleManifest::check_uses`] is the rule a node enforces at
//! install and `meroctl app pack` checks first.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::BundleManifest;

/// Most apps one release references.
pub const MAX_USES: usize = 16;
/// Most bytes of a reference's name.
pub const MAX_USE_NAME_BYTES: usize = 32;
/// Most bytes of a reference's package or range.
pub const MAX_USE_FIELD_BYTES: usize = 128;
/// Most methods of one referenced app a release calls as the person its run serves.
pub const MAX_USE_METHODS: usize = 64;
/// Most bytes of one of those methods' names.
pub const MAX_USE_METHOD_BYTES: usize = 64;

/// How a release holds an app it references.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UseMode {
    /// Created with the referencing app, in its organization, and upgraded with it in one
    /// consent: the two are one unit.
    #[default]
    Create,
    /// An app the deployer already runs: linked, never created or upgraded by the
    /// referencing app; a version outside the range is a warning, not an upgrade.
    Attach,
}

/// One app a release references.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleUse {
    /// The referenced package, e.g. `com.calimero.confidential-kv`.
    pub package: String,
    /// The semver requirement its releases must meet (`^0.1`).
    pub range: String,
    #[serde(default)]
    pub mode: UseMode,
    /// The release the app was built against (`calimero.lock`), inside `range`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// That release's ABI, as the app vendored it: `sha256:<64 hex>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abi: Option<String>,
    /// The referenced app's methods this release calls as the person its run serves, once
    /// they grant it (`SystemCmd::SetDelegation`). Empty: it calls as itself only. Shown on
    /// the grant's consent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
}

/// Why a manifest's `uses` are refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UsesError {
    #[error("a release references at most {MAX_USES} apps")]
    TooMany,
    #[error("reference name {0:?} must be a-z, 0-9 and _, starting with a letter, at most {MAX_USE_NAME_BYTES} bytes")]
    BadName(String),
    #[error("reference {0} names no package, or one longer than {MAX_USE_FIELD_BYTES} bytes")]
    BadPackage(String),
    #[error("reference {0} references the release's own package")]
    SelfReference(String),
    #[error("reference {name}'s range {range:?} is not a semver requirement")]
    BadRange { name: String, range: String },
    #[error("reference {name}'s version {version:?} is not a version inside {range}")]
    VersionOutsideRange {
        name: String,
        version: String,
        range: String,
    },
    #[error("reference {0}'s abi must be sha256: and 64 lowercase hex digits")]
    BadAbi(String),
    #[error("reference {0}'s methods must be at most {MAX_USE_METHODS} distinct method names, none starting with __")]
    BadMethods(String),
}

impl UsesError {
    /// The stable code a node answers with.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        "BAD_USES"
    }
}

/// Whether `name` may name a reference: `a-z`, `0-9` and `_`, starting with a letter, at
/// most [`MAX_USE_NAME_BYTES`]; the name the app's code knows it by.
#[must_use]
pub fn is_use_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USE_NAME_BYTES
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Whether `name` may name a method a release calls as the person: an ABI method name
/// (`A-Za-z0-9_`, no leading digit, at most [`MAX_USE_METHOD_BYTES`]), never a node-own `__`
/// one.
#[must_use]
pub fn is_use_method(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USE_METHOD_BYTES
        && !name.starts_with("__")
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `abi` is `sha256:` and 64 lowercase hex digits.
fn is_abi_digest(abi: &str) -> bool {
    abi.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

impl BundleManifest {
    /// Checks `uses` against the node's install rules: at most [`MAX_USES`], and each
    /// reference well formed (a name, a package other than its own, a semver range holding
    /// its locked version, an ABI digest, distinct method names).
    pub fn check_uses(&self) -> Result<(), UsesError> {
        let Some(uses) = &self.uses else {
            return Ok(());
        };
        if uses.len() > MAX_USES {
            return Err(UsesError::TooMany);
        }
        uses.iter()
            .try_for_each(|(name, reference)| reference.check(name, &self.package))
    }
}

impl BundleUse {
    /// Checks the reference called `name` from a release of `own_package`: a well-formed
    /// name, a package that is not its own, a semver range, a locked version inside it, an ABI
    /// digest, and distinct method names.
    fn check(&self, name: &str, own_package: &str) -> Result<(), UsesError> {
        let name_owned = || name.to_owned();
        if !is_use_name(name) {
            return Err(UsesError::BadName(name_owned()));
        }
        if self.package.is_empty()
            || self.package.len() > MAX_USE_FIELD_BYTES
            || self
                .package
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(UsesError::BadPackage(name_owned()));
        }
        if self.package == own_package {
            return Err(UsesError::SelfReference(name_owned()));
        }
        let bad_range = || UsesError::BadRange {
            name: name_owned(),
            range: self.range.clone(),
        };
        if self.range.len() > MAX_USE_FIELD_BYTES {
            return Err(bad_range());
        }
        let range = semver::VersionReq::parse(&self.range).map_err(|_| bad_range())?;
        if let Some(version) = &self.version {
            if !semver::Version::parse(version).is_ok_and(|v| range.matches(&v)) {
                return Err(UsesError::VersionOutsideRange {
                    name: name_owned(),
                    version: version.clone(),
                    range: self.range.clone(),
                });
            }
        }
        if self.abi.as_deref().is_some_and(|abi| !is_abi_digest(abi)) {
            return Err(UsesError::BadAbi(name_owned()));
        }
        let distinct: BTreeSet<&String> = self.methods.iter().collect();
        if self.methods.len() > MAX_USE_METHODS
            || distinct.len() != self.methods.len()
            || !self.methods.iter().all(|m| is_use_method(m))
        {
            return Err(UsesError::BadMethods(name_owned()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
