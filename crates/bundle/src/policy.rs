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
    /// Each instance's owner, or an organization's `MANAGE_PACKAGE` holders there.
    #[default]
    Owner,
    /// The organization the signing key is bound to: its `MANAGE_PACKAGE` holders upgrade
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

/// What the release declares about the bytes its views stream (`bytes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleBytes {
    /// Its views may stream bytes to callers who are neither the instance's owner nor a member
    /// of its organization, once the owner turns that on.
    pub egress: bool,
}

/// What the release lets its instances' public-link visitors do beyond calling its public
/// methods (`visitors`), signed with the rest
/// ([Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleVisitors {
    /// Visitors publish presence, which members see, and hear the presence a member addresses
    /// to them; false (or absent): the presence routes refuse them `403 VISITOR_ONLY`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub presence: bool,
    /// Visitors open the instance's `/events` stream and hear the events addressed to them
    /// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors));
    /// false (or absent): `/events` refuses them `403 VISITOR_ONLY`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub events: bool,
    /// Visitors send a byte body to a method that takes visitors' bodies, through a link
    /// whose owner allows them
    /// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors));
    /// false (or absent): such a body is refused `403 VISITOR_ONLY`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bodies: bool,
}

#[cfg(test)]
mod tests;
