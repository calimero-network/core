//! Where a system command's state lives: the system group is sharded.
//!
//! The control plane is a **root** group (`SYSTEM_GROUP`, cluster-wide state:
//! the fleet, packages, accounts and their passkeys, the organization directory)
//! and, for each organization, a **tenant** group holding its own state (its
//! members, teams, invites, apps and org-scoped governance), plus a fixed set of
//! **session** groups the session family is sharded over by session id. Every
//! system-family group is hosted on the system voters and follows them.
//!
//! This module decides which shard a command's scope belongs to ([`shard_for`](crate::system::shard::shard_for),
//! [`tenant_of`](crate::system::shard::tenant_of), [`flipped`](crate::system::shard::flipped)) and names the tenant, tenant-app and session group
//! id ranges. The single-group path is gone: there is no switch, and a cluster
//! on a release before the split is not upgraded in place (a hard cutover).
//! Design: <https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>.

use crate::system::Area;
use crate::types::{AppId, OrgId};

/// A Raft group's id (`calimero_log::GroupId`).
pub type GroupId = u64;

/// The system group's id: the root shard.
pub const SYSTEM_GROUP: GroupId = 1;

/// Which [`Area`]s live on the tenant shards: a command in one of them routes to
/// its organization's tenant group, one in any other area stays on root.
pub const fn flipped(area: Area) -> bool {
    matches!(area, Area::Orgs | Area::Apps | Area::Updates)
}

/// The first Raft group id a tenant group may take. App groups climb from 2
/// (`SYSTEM_GROUP` is 1) and never reach this, so tenant groups live in their
/// own high id range: an org's tenant group gets a stable id here without
/// shifting any app group id, and the two id spaces never collide. A monotonic
/// counter (`SystemState::next_tenant_group`) hands them out and never reuses
/// one, so a deleted org's id is never aliased to a new group.
pub const TENANT_GROUP_BASE: GroupId = 1 << 32;

/// The first group id of the tenants' app groups. Once apps live on their
/// organization's tenant group, the tenant allocates its apps' group ids itself
/// (`CreateApp`, `RestoreApp`, `UndoUpgrade` take `next_group + 1`), so each
/// tenant gets its own block of [`TENANT_APP_GROUP_BLOCK`] ids from here, in
/// the order of its tenant group id: no cross-shard allocator round, and two
/// tenants never collide with each other, with root's app groups (below
/// [`TENANT_GROUP_BASE`]) or with the tenant groups (from it, below this).
pub const TENANT_APP_GROUP_BASE: GroupId = 1 << 40;

/// How many app group ids one tenant's block holds (see
/// [`TENANT_APP_GROUP_BASE`]): 2^32, a counter that never reuses an id; 2^24
/// tenants fit below `u64::MAX`.
pub const TENANT_APP_GROUP_BLOCK: GroupId = 1 << 32;

/// The id the app groups of the tenant served by group `tenant_group` count
/// up from: its tenant `next_group` starts here (`SeedTenant`).
pub const fn tenant_app_groups(tenant_group: GroupId) -> GroupId {
    TENANT_APP_GROUP_BASE
        + (tenant_group.saturating_sub(TENANT_GROUP_BASE)) * TENANT_APP_GROUP_BLOCK
}

/// How many session groups the session family (refresh tokens, revoked
/// sessions) shards into, by session id ([`session_shard`]). Fixed for a
/// cluster's life: changing it would move sessions between groups. More groups
/// than voters, so their leaders (and the write load) spread over the voters,
/// but few: each group's read-index round is shared only by the requests on that
/// group, and at 16 groups a kept refresh ran at 4,330/s against 6,319/s at 4
/// (`cluster_throughput`, [design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md)).
pub const SESSION_SHARDS: u32 = 4;

/// The first session group id: the [`SESSION_SHARDS`] ids just below
/// [`TENANT_APP_GROUP_BASE`], at the top of the tenant group range, which the
/// tenant groups (counting up from [`TENANT_GROUP_BASE`]) never reach.
pub const SESSION_GROUP_BASE: GroupId = TENANT_APP_GROUP_BASE - SESSION_SHARDS as GroupId;

/// Whether `group` is a tenant system group (not root, not a session group,
/// not an app group).
pub const fn is_tenant_group(group: GroupId) -> bool {
    group >= TENANT_GROUP_BASE && group < SESSION_GROUP_BASE
}

/// Whether `group` is a session group ([`SESSION_SHARDS`]).
pub const fn is_session_group(group: GroupId) -> bool {
    group >= SESSION_GROUP_BASE && group < TENANT_APP_GROUP_BASE
}

/// Whether `group` is an app group: root's or an organization's.
pub const fn is_app_group(group: GroupId) -> bool {
    group > SYSTEM_GROUP
        && group != GroupId::MAX
        && !is_tenant_group(group)
        && !is_session_group(group)
}

/// The session shard session `session` lives in: the first eight bytes of
/// `SHA-256("calimero.session-shard.v1\0" || session)`, modulo
/// [`SESSION_SHARDS`] — the same on every node, for every release. By session,
/// not account: a session's refresh token is drawn before the node knows whose
/// account signs in, and names its shard ([`refresh_shard`]).
pub fn session_shard(session: &str) -> u32 {
    let mut input = b"calimero.session-shard.v1\0".to_vec();
    input.extend_from_slice(session.as_bytes());
    let digest = calimero_identity::sha256(&input);
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    // The remainder of a division by a `u32` fits a `u32`.
    u32::try_from(u64::from_be_bytes(head) % u64::from(SESSION_SHARDS)).unwrap_or(0)
}

/// A family of control-plane records that [ranges] will split: each is keyed by a hash of
/// its owner id ([`owner_hash`]), so a range of a family is a contiguous range of keys.
///
/// [ranges]: https://github.com/calimero-network/core/blob/master/docs/design/control-plane-at-scale.md#families-and-ranges
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// Organizations, their members, capabilities and member metadata.
    Orgs,
    /// Accounts, their activity and their passkeys' credentials.
    Accounts,
    /// Refresh tokens, exchanged tokens and revoked sessions.
    Sessions,
}

impl Family {
    /// The family's name in [`owner_hash`]'s domain.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Orgs => "orgs",
            Self::Accounts => "accounts",
            Self::Sessions => "sessions",
        }
    }
}

/// The 64-bit hash that leads the keys of `owner`'s rows in `family`: the first eight bytes,
/// big-endian, of `SHA-256("calimero.range.v1\0" || family || "\0" || owner)`. The domain
/// names the family, so one id hashes differently in each family, and the version, so a
/// later hash is a new domain. The same on every node, for every release: changing it re-keys
/// the family's rows. [`session_shard`] keeps its own domain: it chose a session's group
/// before ranges were named, and a refresh token carries its result.
pub fn owner_hash(family: Family, owner: &str) -> u64 {
    let mut input = b"calimero.range.v1\0".to_vec();
    input.extend_from_slice(family.name().as_bytes());
    input.push(0);
    input.extend_from_slice(owner.as_bytes());
    let digest = calimero_identity::sha256(&input);
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(head)
}

/// The Raft group serving session shard `shard`.
pub const fn session_group(shard: u32) -> GroupId {
    SESSION_GROUP_BASE + shard as GroupId
}

/// The prefix a sharded session's refresh token starts with: `rt_s<shard>.`,
/// so the token alone routes its exchange. Opaque to clients.
#[must_use]
pub fn refresh_prefix(shard: u32) -> String {
    format!("rt_s{shard}.")
}

/// The session shard a refresh token names ([`refresh_prefix`]); `None` for a
/// token of an unsharded session (`rt_<random>`), which lives on root.
#[must_use]
pub fn refresh_shard(token: &str) -> Option<u32> {
    let rest = token.strip_prefix("rt_s")?;
    let (shard, _) = rest.split_once('.')?;
    shard.parse().ok().filter(|k| *k < SESSION_SHARDS)
}

/// Which control-plane shard a piece of state lives in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ShardId {
    #[default]
    /// Cluster-wide state shared by every tenant: the fleet, the package
    /// registry, the sign-up and deployment policy, the cluster version.
    Root,
    /// One organization's own state: its members and teams, its apps, the
    /// sessions and recovery of its accounts.
    Tenant(OrgId),
    /// One shard of the session family (refresh tokens, revoked sessions), by
    /// session id ([`session_shard`]).
    Session(u32),
}

impl ShardId {
    /// The organization whose tenant group this is; `None` for root and a session group.
    pub fn tenant_org(&self) -> Option<OrgId> {
        match self {
            Self::Tenant(org) => Some(org.clone()),
            Self::Root | Self::Session(_) => None,
        }
    }
}

/// The scope a system command acts on, read from the command itself. Some
/// commands name their organization directly ([`Scope::Org`]); others name an
/// app or an app invite whose **owning organization is the tenant**, read from
/// system state at routing time ([`Scope::OfApp`], [`Scope::OfAppInvite`]), so
/// scope is not a pure function of the command (see the design note). A command that names no
/// organization at all is cluster-wide ([`Scope::Cluster`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Cluster-wide: no single organization owns the change.
    Cluster,
    /// Scoped to the named organization.
    Org(OrgId),
    /// Scoped to the organization that owns the named app.
    OfApp(AppId),
    /// Scoped to the organization of the app an instance invite (by its key)
    /// is for.
    OfAppInvite(String),
}

/// The organization a command's scope belongs to, or `None` for cluster-wide.
/// For [`Scope::OfApp`] and [`Scope::OfAppInvite`] the owning organization is read
/// from system state through `resolve_org` (the cross-shard read); a resolver
/// that cannot answer (or the `|_| None` used before the state is wired in)
/// leaves the tenant unresolved, and [`shard_for`] then routes to the root.
pub fn tenant_of(scope: &Scope, resolve_org: impl Fn(&Scope) -> Option<OrgId>) -> Option<OrgId> {
    match scope {
        Scope::Cluster => None,
        Scope::Org(org) => Some(org.clone()),
        Scope::OfApp(_) | Scope::OfAppInvite(_) => resolve_org(scope),
    }
}

/// The shard a command routes to: its organization's tenant group, or root for
/// a cluster-scoped command and for one whose organization is unresolved.
pub fn shard_for(tenant: Option<OrgId>) -> ShardId {
    tenant.map_or(ShardId::Root, ShardId::Tenant)
}

#[cfg(test)]
mod tests {
    use super::SYSTEM_GROUP;
    use super::*;

    /// The owner hash is the one the design note names: the first eight bytes, big-endian, of
    /// SHA-256 over the domain, the family and the owner (these values were computed apart
    /// from this code, with Python's `hashlib`). One id hashes differently in each family.
    #[test]
    fn an_owner_hashes_to_the_named_sha_256_prefix_in_its_family() {
        assert_eq!(
            owner_hash(Family::Accounts, "alice"),
            523_459_639_369_187_825
        );
        assert_eq!(owner_hash(Family::Orgs, "alice"), 5_589_827_092_839_589_870);
        assert_eq!(
            owner_hash(Family::Sessions, "s1"),
            6_525_366_730_570_228_529
        );
    }

    #[test]
    fn a_named_org_is_its_own_tenant_a_cluster_scope_has_none() {
        let none = |_: &Scope| None;
        assert_eq!(tenant_of(&Scope::Cluster, none), None);
        assert_eq!(
            tenant_of(&Scope::Org("acme".into()), none),
            Some("acme".into())
        );
    }

    #[test]
    fn an_app_or_invite_scope_resolves_its_org_from_state() {
        // The resolver stands in for the cross-shard read of the owning org.
        let owner = |s: &Scope| match s {
            Scope::OfApp(_) | Scope::OfAppInvite(_) => Some("acme".to_owned()),
            _ => None,
        };
        assert_eq!(
            tenant_of(&Scope::OfApp("app1".into()), owner),
            Some("acme".into())
        );
        assert_eq!(
            tenant_of(&Scope::OfAppInvite("key".into()), owner),
            Some("acme".into())
        );
        // Before the state is wired in, the tenant is unresolved.
        assert_eq!(tenant_of(&Scope::OfApp("app1".into()), |_| None), None);
    }

    #[test]
    fn a_known_tenant_routes_to_its_shard_and_anything_else_to_root() {
        assert_eq!(
            shard_for(Some("acme".into())),
            ShardId::Tenant("acme".into())
        );
        assert_eq!(shard_for(None), ShardId::Root);
        assert_eq!(
            shard_for(tenant_of(&Scope::Cluster, |_| None)),
            ShardId::Root
        );
    }

    #[test]
    fn each_tenant_allocates_app_groups_from_its_own_block() {
        let first = TENANT_GROUP_BASE;
        let second = TENANT_GROUP_BASE + 1;
        assert_eq!(tenant_app_groups(first), TENANT_APP_GROUP_BASE);
        assert_eq!(
            tenant_app_groups(second),
            TENANT_APP_GROUP_BASE + TENANT_APP_GROUP_BLOCK
        );
        // Neither block is a tenant group, and both are above every tenant group.
        assert!(is_tenant_group(first) && is_tenant_group(second));
        assert!(!is_tenant_group(tenant_app_groups(first)));
        assert!(!is_tenant_group(tenant_app_groups(second) + 5));
        assert!(!is_tenant_group(SYSTEM_GROUP) && !is_tenant_group(2));
        assert!(is_app_group(2) && is_app_group(tenant_app_groups(first) + 1));
        assert!(!is_app_group(0) && !is_app_group(SYSTEM_GROUP) && !is_app_group(GroupId::MAX));
        assert!(!is_app_group(first) && !is_app_group(SESSION_GROUP_BASE));
    }

    #[test]
    fn a_session_lands_in_one_session_group_its_token_names() {
        let k = session_shard("sess-1");
        assert_eq!(k, session_shard("sess-1"));
        assert!(k < SESSION_SHARDS);
        let g = session_group(k);
        assert!(is_session_group(g) && !is_tenant_group(g));
        assert!(!is_session_group(TENANT_GROUP_BASE) && !is_session_group(TENANT_APP_GROUP_BASE));
        let token = format!("{}abc", refresh_prefix(k));
        assert_eq!(refresh_shard(&token), Some(k));
        assert_eq!(refresh_shard("rt_abc"), None);
        assert_eq!(refresh_shard("rt_s999.x"), None);
        let shards: std::collections::BTreeSet<u32> =
            (0..300).map(|i| session_shard(&format!("s-{i}"))).collect();
        assert!(
            shards.len() > SESSION_SHARDS as usize / 2,
            "{}",
            shards.len()
        );
    }
}
