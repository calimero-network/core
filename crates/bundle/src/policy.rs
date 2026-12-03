//! What a release declares about its instances, each a single signed word in the manifest:
//! who upgrades them (`upgrades`), which organization they go into (`instanceOrg`), whether
//! they take guests (`guests`), where they may move (`lineage`) and how their files may leave
//! (`files.grants`).
//!
//! Every field is optional and an older node ignores it; an unknown word fails to parse, so
//! the bundle is refused rather than read with a policy it did not declare.

use serde::{Deserialize, Serialize};

/// Who upgrades a package's instances (`upgrades`). Absent means [`Self::Owner`]. It may only
/// move toward owners: once a release declares `owner`, a node refuses a later `publisher`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpgradeAuthority {
    /// Each instance's owner, or an organization's `MANAGE_APPLICATION` holders there.
    #[default]
    Owner,
    /// The organization the signing key is bound to: its `MANAGE_APPLICATION` holders upgrade
    /// every instance. Until it binds the key (`BindPublisher`), nobody upgrades them.
    Publisher,
}

impl UpgradeAuthority {
    /// Whether this is the default, [`Self::Owner`] (left out when stored).
    #[must_use]
    pub fn is_owner(&self) -> bool {
        *self == Self::Owner
    }
}

/// The organization an instance is created in (`instanceOrg`). Absent means [`Self::Either`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InstanceOrg {
    /// Every instance comes with an organization of its own, made with it (its creator the
    /// owner); a request may not name an existing one.
    Standalone,
    /// An organization its creator is already in: the one named, or their only one. Never
    /// makes one.
    Org,
    /// The organization named, else the creator's only one, else (they are in none) a new
    /// one, as [`Self::Standalone`] makes.
    #[default]
    Either,
}

impl InstanceOrg {
    /// The manifest's word for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standalone => "standalone",
            Self::Org => "org",
            Self::Either => "either",
        }
    }
}

/// Whether an instance takes guests, accounts outside its organization (`guests`). Absent
/// means [`Self::Forbidden`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestPolicy {
    /// An instance's listed accounts reach it without joining its organization, where the
    /// organization allows guests too.
    Allowed,
    /// Only the organization's members reach an instance.
    #[default]
    Forbidden,
}

impl GuestPolicy {
    /// The manifest's word for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Forbidden => "forbidden",
        }
    }
}

/// Where a package's instances may move (`lineage`). Absent means [`Self::Free`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lineage {
    /// An instance moves to any release its upgrader may name.
    #[default]
    Free,
    /// An instance created from, or upgraded into, such a release stays on its package and
    /// signer, never moving to an older release; nothing unpins it.
    Pinned,
}

impl Lineage {
    /// Whether this is the default, [`Self::Free`] (left out when stored).
    #[must_use]
    pub fn is_free(&self) -> bool {
        *self == Self::Free
    }
}

/// A way an instance's files may leave the cluster beyond its owner and organization
/// (`files.grants`). A node installs a release declaring one only from the cluster version
/// that brings it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileGrants {
    /// The app's runs may grant one caller the export of one file for a few minutes
    /// (`runs.grant-export`): the caller then exports it as the owner would.
    Export,
    /// The app's runs may ask that a file be readable by anyone (`runs.request-public`); a
    /// person (the instance's owner or an admin of its organization) approves each request.
    Public,
}

impl FileGrants {
    /// The manifest's word for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Export => "export",
            Self::Public => "public",
        }
    }
}

/// What a release declares about its instances' files (`files`). Absent: only the owner and
/// the organization's members export a file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleFiles {
    /// The ways a file may leave ([`FileGrants`]): distinct, at least one, sorted; the single
    /// word `"export"` reads as `["export"]`.
    #[serde(deserialize_with = "file_grants")]
    pub grants: Vec<FileGrants>,
}

impl BundleFiles {
    /// Whether the release declares `grant`.
    #[must_use]
    pub fn declares(&self, grant: FileGrants) -> bool {
        self.grants.contains(&grant)
    }
}

/// What the release declares about the bytes its views stream (`bytes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleBytes {
    /// Its views may stream bytes to callers who are neither the instance's owner nor a member
    /// of its organization, once the owner turns that on.
    pub egress: bool,
}

/// Reads `files.grants`: one word or a list of distinct words, at least one, returned
/// sorted. A node reads a release record's grants with it too.
///
/// # Errors
/// An unknown word, an empty list or a word named twice.
pub fn file_grants<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<FileGrants>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(FileGrants),
        Many(Vec<FileGrants>),
    }
    let mut grants = match OneOrMany::deserialize(d)? {
        OneOrMany::One(one) => vec![one],
        OneOrMany::Many(many) => many,
    };
    let named = grants.len();
    grants.sort();
    grants.dedup();
    if grants.is_empty() || grants.len() != named {
        return Err(serde::de::Error::custom(
            "files.grants names each of export and public at most once, and at least one",
        ));
    }
    Ok(grants)
}

#[cfg(test)]
mod tests;
