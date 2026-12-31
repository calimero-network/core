//! Keeping root and the tenant groups in step once the control plane shards by
//! tenant.
//!
//! An organization's tenant group is authoritative for the organization's own
//! state (its record, its apps, their invites); root keeps a **mirror** of those
//! records for the cluster-wide machinery that reads them (Raft admission, app
//! hosting and placement, bundle collection, cross-organization reads). The
//! other way round, a tenant's `apply` reads root's cluster-wide registries (the
//! package registry and bundles, the fleet, governance, quotas, deployments),
//! so each tenant holds a **replica** of those. Both directions are written by
//! the node, never by a client: `SyncTenantRoot` brings a tenant's replica to
//! root's records, `MirrorTenant` brings root's mirror to a tenant's records.
//! Each entry names the index of the source it reflects and the index it was
//! computed against (`base`); `apply` refuses one computed against another base
//! (compare-and-set), so a node with a stale view never rolls a newer copy back
//! — it recomputes and tries again. Determinism holds: each shard applies only
//! what its own log carries.
//!
//! Design: <https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>
//! ("The `Apps` flip: tenants authoritative, root mirrors").

use std::collections::{BTreeMap, BTreeSet};

use calimero_primitives::limits::MAX_ENTRY_BYTES;
use serde::{Deserialize, Serialize};

use super::{
    BundleRecord, Deployer, DeployerGrant, Deployment, Governance, Grantee, MovedOut, OrgQuotas,
    PackageRecord, PoolConfig, PublisherBinding, Quotas, Rejection, SystemCmd, SystemState,
};
use crate::types::{AppId, AppInvite, AppRecord, NodeRecord, Org, OrgId};

/// The size past which a sync or mirror is split over several entries, well
/// under `calimero_log::MAX_ENTRY_BYTES`.
pub const SYNC_ENTRY_BYTES: usize = 512 * 1024;

/// One of root's records a tenant replicates: its value at root, or `None` once
/// root dropped it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RootRecord {
    Package {
        name: String,
        record: Option<PackageRecord>,
    },
    Bundle {
        hash: String,
        record: Option<BundleRecord>,
    },
    Node {
        id: u64,
        record: Option<NodeRecord>,
    },
    Deployment {
        id: String,
        record: Option<Deployment>,
    },
    Publisher {
        signer: String,
        record: Option<PublisherBinding>,
    },
    PackageOrigin {
        package: String,
        record: Option<crate::origins::PackageOrigin>,
    },
    /// Another organization's record, as root mirrors it: one a deployment is
    /// owned by or a release serves, which this tenant's rules read (whether a
    /// deployment still serves its offer, who sees a private release).
    Org {
        id: OrgId,
        record: Option<Box<Org>>,
    },
    /// A member's account (its passkeys) as root's directory holds it: the
    /// identity the tenant verifies the member's consent against, kept as root
    /// changes it (a passkey added or removed after the member joined).
    Account {
        id: crate::types::AccountId,
        record: Option<Box<crate::types::Account>>,
    },
    /// An API key a command names (an upgrade key's consent), as root holds
    /// it under its hash: whether it still stands is judged where it applies.
    ApiKey {
        hash: String,
        record: Option<Box<crate::types::ApiKeyRecord>>,
    },
    /// Root's small cluster-wide records, whole.
    Cluster(Box<ClusterRecords>),
}

/// Root's small cluster-wide records a tenant replicates whole: the fleet's
/// bounds and pools, the governance and what it holds, the deployers.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterRecords {
    pub quotas: Quotas,
    pub org_quotas: BTreeMap<String, OrgQuotas>,
    pub pools: BTreeMap<String, PoolConfig>,
    pub price_table: Option<super::PriceTable>,
    pub removed_nodes: BTreeSet<u64>,
    pub governance: Option<Governance>,
    pub operator_key: Option<crate::proof::OperatorKey>,
    pub operator_releases: BTreeSet<String>,
    pub operator_outbound: BTreeMap<String, crate::types::OutboundApproval>,
    pub release_deadlines: BTreeMap<String, u64>,
    /// Left out when empty, so the records of a cluster managing no package write as before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub managed_packages: BTreeMap<String, String>,
    pub unbound_publishers: BTreeMap<String, u64>,
    /// Left out when empty, so the records of a cluster naming no app write as before.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_names: BTreeMap<String, String>,
    pub deployers: BTreeMap<String, DeployerGrant>,
    pub cluster_owner: Option<Deployer>,
}

impl ClusterRecords {
    fn of(s: &SystemState) -> Self {
        Self {
            quotas: s.fleet.quotas.clone(),
            org_quotas: s.fleet.org_quotas.clone().into_inner(),
            pools: s.fleet.pools.clone(),
            price_table: *s.fleet.price_table,
            removed_nodes: s.fleet.removed_nodes.clone(),
            governance: s.governance.clone(),
            operator_key: s.fleet.operator_key.clone(),
            operator_releases: s.approvals.operator_releases.clone(),
            operator_outbound: s.approvals.operator_outbound.clone().into_inner(),
            release_deadlines: s.approvals.release_deadlines.clone().into_inner(),
            managed_packages: s.approvals.managed_packages.clone().into_inner(),
            unbound_publishers: s.packages.unbound_publishers.clone().into_inner(),
            app_names: s.packages.app_names.clone().into_inner(),
            deployers: s.deployments.deployers.clone().into_inner(),
            cluster_owner: s.deployments.cluster_owner.clone(),
        }
    }

    fn put(self, s: &mut SystemState) {
        *s.fleet.quotas = self.quotas;
        let _old = s.fleet.org_quotas.replace(self.org_quotas);
        *s.fleet.pools = self.pools;
        *s.fleet.price_table = self.price_table;
        *s.fleet.removed_nodes = self.removed_nodes;
        *s.governance = self.governance;
        *s.fleet.operator_key = self.operator_key;
        *s.approvals.operator_releases = self.operator_releases;
        let _old = s
            .approvals
            .operator_outbound
            .replace(self.operator_outbound);
        let _old = s
            .approvals
            .release_deadlines
            .replace(self.release_deadlines);
        let _old = s.approvals.managed_packages.replace(self.managed_packages);
        let _old = s
            .packages
            .unbound_publishers
            .replace(self.unbound_publishers);
        let _old = s.packages.app_names.replace(self.app_names);
        let _old = s.deployments.deployers.replace(self.deployers);
        *s.deployments.cluster_owner = self.cluster_owner;
    }
}

/// Whether two records are the same, by what they serialize to: what a replica
/// or a mirror holds is what the log carried.
pub(super) fn same<T: Serialize>(a: &T, b: &T) -> bool {
    serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
}

/// The `(key, value-or-gone)` changes that bring `held` to `source`.
fn diff_map<K: Ord + Clone, V: Clone + Serialize>(
    held: &BTreeMap<K, V>,
    source: &BTreeMap<K, V>,
) -> Vec<(K, Option<V>)> {
    let mut out: Vec<(K, Option<V>)> = source
        .iter()
        .filter(|(k, v)| held.get(*k).is_none_or(|h| !same(h, *v)))
        .map(|(k, v)| (k.clone(), Some(v.clone())))
        .collect();
    out.extend(
        held.keys()
            .filter(|k| !source.contains_key(*k))
            .map(|k| (k.clone(), None)),
    );
    out
}

/// What a tenant replica `tenant` lacks of `root`'s registries, empty when it
/// holds them all as root does. `changed`, when known, is every account root changed since
/// the tenant last held its members' accounts as root did
/// ([`SystemMachine::accounts_changed_since`](super::SystemMachine::accounts_changed_since)):
/// only those of its members are read; `None` reads every member's.
#[must_use]
pub fn root_diff(
    tenant: &SystemState,
    root: &SystemState,
    own: &str,
    named_accounts: &BTreeSet<String>,
    registries: bool,
    changed: Option<&BTreeSet<String>>,
) -> Vec<RootRecord> {
    let mut out = Vec::new();
    if registries {
        registries_diff(tenant, root, own, &mut out);
    }
    // This organization's members' accounts (those root changed since, when known), as
    // root's directory holds them, and any other account the command about to apply names
    // (a guest granted, the account recovering the organization, a new owner).
    let members = tenant.orgs.records.get(own);
    let members: Vec<&String> = match (members, changed) {
        (None, _) => Vec::new(),
        (Some(o), None) => o.members.keys().collect(),
        (Some(o), Some(changed)) => changed
            .iter()
            .filter(|a| o.members.contains_key(*a))
            .collect(),
    };
    let accounts: BTreeSet<&String> = members
        .into_iter()
        .chain(
            named_accounts
                .iter()
                .filter(|s| root.accounts.records.contains_key(*s)),
        )
        .collect();
    // A tenant keeps each account's tenant view (`Account::tenant_view`).
    for id in accounts {
        let (held, source) = (
            tenant.accounts.records.get(id),
            root.accounts.records.get(id).map(|a| a.tenant_view()),
        );
        let differs = match (&held, &source) {
            (Some(h), Some(r)) => !same(h, r),
            (None, None) => false,
            _ => true,
        };
        if differs {
            out.push(RootRecord::Account {
                id: id.clone(),
                record: source.map(Box::new),
            });
        }
    }
    // API keys a command names by their id, and those of the accounts it
    // names (an upgrade key's consent names its key inside the proof), as root
    // holds them (or gone).
    for (hash, key) in
        root.accounts.api_keys.iter().filter(|(_, k)| {
            named_accounts.contains(&k.key_id) || named_accounts.contains(&k.account)
        })
    {
        if tenant
            .accounts
            .api_keys
            .get(hash)
            .is_none_or(|held| !same(held, key))
        {
            out.push(RootRecord::ApiKey {
                hash: hash.clone(),
                record: Some(Box::new(key.clone())),
            });
        }
    }
    for hash in tenant
        .accounts
        .api_keys
        .keys()
        .filter(|h| !root.accounts.api_keys.contains_key(*h))
    {
        out.push(RootRecord::ApiKey {
            hash: hash.clone(),
            record: None,
        });
    }
    out
}

/// Another organization's record as root has it, but in each run root does not call finished the
/// apps this replica (`held`) noted as moved stay so: root hears of a move here from the run's
/// own organization, once the run comes back to it.
fn keep_moved(mut org: Org, held: Option<&Org>) -> Org {
    let open = org.upgrade_runs.iter_mut().filter(|(_, r)| !r.finished);
    for (id, run) in open {
        let moved = held.and_then(|h| h.upgrade_runs.get(id)).map(|r| &r.done);
        for app in moved.into_iter().flatten() {
            if run.apps.contains(app) && !run.done.contains(app) {
                let _failure = run.failed.remove(app);
                run.done.push(app.clone());
            }
        }
    }
    org
}

/// Keeps in `records` a sync brings the apps their open runs moved on the replica as it is when
/// they are written: an app may have moved since they were worked out.
pub fn keep_moved_since(records: &mut [RootRecord], held: &SystemState) {
    for record in records {
        if let RootRecord::Org {
            id,
            record: Some(org),
        } = record
        {
            **org = keep_moved((**org).clone(), held.orgs.records.get(id));
        }
    }
}

/// The organizations root's registries name, deployment owners and the organizations releases
/// serve: every tenant's replica of root holds their records, and with them their runs.
#[must_use]
pub fn named_orgs(root: &SystemState) -> BTreeSet<&OrgId> {
    root.deployments
        .records
        .values()
        .filter_map(|d| match &d.owner {
            Deployer::Org(o) => Some(o),
            Deployer::Account(_) => None,
        })
        .chain(
            root.packages
                .records
                .values()
                .flat_map(|p| p.versions.values())
                .flat_map(|v| v.orgs.iter()),
        )
        .collect()
}

/// The packages as a tenant keeps them ([`PackageRecord::tenant_view`]). A whole record an
/// earlier release brought there counts as the same: nodes of both releases in one cluster do
/// not send it back and forth.
fn tenant_packages(of: &BTreeMap<String, PackageRecord>) -> BTreeMap<String, PackageRecord> {
    let views = of.iter().map(|(name, p)| (name.clone(), p.tenant_view()));
    views.collect()
}

/// The part of [`root_diff`] that scans root's registries whole (the other
/// organizations they name, packages, bundles, nodes, deployments, publishers,
/// origins, the cluster's records): skipped when the caller knows the replica
/// already matched root at root's current index.
fn registries_diff(tenant: &SystemState, root: &SystemState, own: &str, out: &mut Vec<RootRecord>) {
    // Never this tenant's own record, which is its own.
    let mut named = named_orgs(root);
    named.retain(|o| o.as_str() != own);
    let held: BTreeMap<OrgId, Org> = tenant
        .orgs
        .records
        .iter()
        .filter(|(id, _)| id.as_str() != own)
        .map(|(id, o)| (id.clone(), o.clone()))
        .collect();
    let source: BTreeMap<OrgId, Org> = named
        .into_iter()
        .filter_map(|id| {
            let o = root.orgs.records.get(id)?;
            Some((id.clone(), keep_moved(o.clone(), held.get(id))))
        })
        .collect();
    out.extend(
        diff_map(&held, &source)
            .into_iter()
            .map(|(id, record)| RootRecord::Org {
                id,
                record: record.map(Box::new),
            }),
    );
    out.extend(
        diff_map(
            &tenant_packages(&tenant.packages.records),
            &tenant_packages(&root.packages.records),
        )
        .into_iter()
        .map(|(name, record)| RootRecord::Package { name, record }),
    );
    out.extend(
        diff_map(&tenant.packages.bundles, &root.packages.bundles)
            .into_iter()
            .map(|(hash, record)| RootRecord::Bundle { hash, record }),
    );
    out.extend(
        diff_map(&tenant.fleet.nodes, &root.fleet.nodes)
            .into_iter()
            .map(|(id, record)| RootRecord::Node { id, record }),
    );
    out.extend(
        diff_map(&tenant.deployments.records, &root.deployments.records)
            .into_iter()
            .map(|(id, record)| RootRecord::Deployment { id, record }),
    );
    out.extend(
        diff_map(&tenant.packages.publishers, &root.packages.publishers)
            .into_iter()
            .map(|(signer, record)| RootRecord::Publisher { signer, record }),
    );
    out.extend(
        diff_map(
            &tenant.packages.package_origins,
            &root.packages.package_origins,
        )
        .into_iter()
        .map(|(package, record)| RootRecord::PackageOrigin { package, record }),
    );
    let cluster = ClusterRecords::of(root);
    if !same(&ClusterRecords::of(tenant), &cluster) {
        out.push(RootRecord::Cluster(Box::new(cluster)));
    }
}

fn put<K, V>(map: &mut impl Put<K, V>, key: K, record: Option<V>) {
    map.put(key, record);
}

/// A map a record replaces an entry of: a plain one, or a field of the state kept a row per
/// key.
trait Put<K, V> {
    /// Set `key` to `record`, or remove it on `None`.
    fn put(&mut self, key: K, record: Option<V>);
}

impl<K: Ord, V> Put<K, V> for BTreeMap<K, V> {
    fn put(&mut self, key: K, record: Option<V>) {
        match record {
            Some(v) => {
                let _prev = self.insert(key, v);
            }
            None => {
                let _gone = self.remove(&key);
            }
        }
    }
}

impl<K: Ord + Clone, V: Clone, L> Put<K, V> for crate::system::TrackedMap<K, V, L> {
    fn put(&mut self, key: K, record: Option<V>) {
        match record {
            Some(v) => {
                let _prev = self.insert(key, v);
            }
            None => {
                let _gone = self.remove(&key);
            }
        }
    }
}

/// Apply a `SyncTenantRoot` on a tenant state: refused unless computed against
/// the replica as it stands (`base`), then each record replaces the replica's,
/// and the replica reflects root through `through`.
///
/// # Errors
/// The sync was computed against another replica than this one.
pub fn apply_sync(
    s: &mut SystemState,
    own: &str,
    base: u64,
    through: u64,
    records: Vec<RootRecord>,
) -> Result<(), Rejection> {
    if *s.root_through != base {
        return Err("a stale root sync: computed against another replica".into());
    }
    for record in records {
        match record {
            RootRecord::Package { name, record } => put(&mut s.packages.records, name, record),
            RootRecord::Bundle { hash, record } => put(&mut s.packages.bundles, hash, record),
            RootRecord::Node { id, record } => put(&mut *s.fleet.nodes, id, record),
            RootRecord::Deployment { id, record } => put(&mut s.deployments.records, id, record),
            RootRecord::Publisher { signer, record } => {
                put(&mut s.packages.publishers, signer, record)
            }
            RootRecord::PackageOrigin { package, record } => {
                put(&mut s.packages.package_origins, package, record);
            }
            RootRecord::Org { id, record } => {
                // Never the tenant's own record, which this tenant writes.
                if id != own {
                    put(&mut s.orgs.records, id, record.map(|o| *o));
                }
            }
            // A joint account's rule is fixed: a copy that says otherwise is not root's.
            RootRecord::Account { id, record } if hides_joint_rule(s, &id, record.as_deref()) => {
                tracing::warn!("a root sync changed the rule of a joint account; kept it");
            }
            RootRecord::Account { id, record } => match record {
                Some(a) => {
                    let _new = s.accounts.records.insert(id, *a);
                }
                None => {
                    let _gone = s.accounts.records.remove(&id);
                }
            },
            RootRecord::ApiKey { hash, record } => {
                put(&mut s.accounts.api_keys, hash, record.map(|k| *k))
            }
            RootRecord::Cluster(c) => c.put(s),
        }
    }
    *s.root_through = s.root_through.max(through);
    Ok(())
}

/// Whether `record` carries another rule than the id `id` commits to, or passes the joint
/// account held as `id` off as none.
fn hides_joint_rule(s: &SystemState, id: &str, record: Option<&crate::types::Account>) -> bool {
    let joint = record.is_some_and(|a| a.joint.is_some());
    let forged = joint && !record.is_some_and(|a| a.account_id == id && a.rule_fits());
    forged || (!joint && s.is_joint(id))
}

/// Why root refuses a `MirrorTenant` for an organization it no longer binds:
/// `Node::mirror_tenant` stops on it rather than retrying.
pub const MIRROR_OF_DELETED_ORG: &str =
    "a tenant mirror of an organization no longer bound: it was deleted";

/// Why root refuses a `MirrorTenant` read from another tenant group than the one it binds
/// the organization to: an organization deleted since, whose id a new one took
/// (`Node::mirror_tenant` stops on it rather than retrying).
pub const MIRROR_OF_EARLIER_ORG: &str =
    "a tenant mirror from another group than the organization's: an earlier organization under this id";

/// One of a tenant's records root mirrors: its value at the tenant, or `None`
/// once the tenant dropped it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TenantRecord {
    Org {
        record: Option<Box<Org>>,
    },
    App {
        id: AppId,
        record: Option<Box<AppRecord>>,
        /// Gone from this organization to another (`ReleaseApp`): root
        /// re-homes it rather than deleting it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        moved_to: Option<MovedOut>,
    },
    AppInvite {
        key: String,
        record: Option<AppInvite>,
    },
}

/// The part of an organization's record root mirrors: all of it, but its own
/// metadata stands in as a placeholder of the same size, and the moves waiting in it are named. Only the organization's
/// readers use the metadata itself, and every node reads it from the tenant group
/// it holds (`Node::org_of`); other organizations' tenants read only its size,
/// for the per-account metadata bound (`state_caps::check_metadata`). So a
/// `SetOrgMetadata` that keeps the size costs its tenant one entry and root none.
/// Members' metadata stays whole: root-side readers name members by it (the
/// consent page).
#[must_use]
pub fn root_view(org: &crate::types::Org, tenant: &SystemState) -> crate::types::Org {
    let waiting = tenant.apps.waiting_moves.iter();
    crate::types::Org {
        metadata: same_size(&org.metadata),
        arriving: waiting
            .map(|(app, w)| (w.judged.nonce.clone(), app.clone()))
            .collect(),
        ..org.clone()
    }
}

/// A JSON value of the same serialized size as `v` (`Null` for `Null`): a
/// string of as many `x` as leaves the size unchanged.
fn same_size(v: &serde_json::Value) -> serde_json::Value {
    let bytes = super::state_caps::json_bytes(v);
    // `null` and a one-byte scalar (a digit) have no smaller stand-in.
    if bytes < 2 {
        return v.clone();
    }
    // A JSON string of `n` plain characters serializes to `n + 2` bytes.
    let chars = usize::try_from(bytes.saturating_sub(2)).unwrap_or(0);
    serde_json::Value::String("x".repeat(chars))
}

/// Whether `metadata` is what [`root_view`] leaves in an organization's record in place of its own.
pub(super) fn is_stand_in(metadata: &serde_json::Value) -> bool {
    metadata.is_string() && *metadata == same_size(metadata)
}

/// What root's mirror of organization `org` lacks of its tenant's records
/// (`tenant`), empty when it mirrors them all.
#[must_use]
pub fn mirror_diff(org: &str, root: &SystemState, tenant: &SystemState) -> Vec<TenantRecord> {
    let mut out = Vec::new();
    let org_held = root.orgs.records.get(org);
    let source = (tenant.orgs.records.get(org)).map(|o| root_view(o, tenant));
    let org_changed = match (org_held, &source) {
        (Some(h), Some(t)) => !same(h, t),
        (None, None) => false,
        _ => true,
    };
    if org_changed {
        out.push(TenantRecord::Org {
            record: source.map(Box::new),
        });
    }
    let of_org = |s: &SystemState| -> BTreeMap<AppId, AppRecord> {
        s.apps
            .records
            .iter()
            .filter(|(_, a)| a.org == org)
            .map(|(id, a)| (id.clone(), a.clone()))
            .collect()
    };
    let (mut held, holds) = (of_org(root), of_org(tenant));
    // One root was handed is reported once, though root's record of it is the same.
    held.retain(|id, _| !(root.apps.moved_in.contains_key(id) && holds.contains_key(id)));
    out.extend(
        diff_map(&held, &holds)
            .into_iter()
            // Root may name this organization once the source let the app go: it is not gone.
            .filter(|(id, _)| !tenant.apps.waiting_moves.contains_key(id))
            .filter(|(id, record)| record.is_some() || !never_came(id, root, tenant))
            .map(|(id, record)| TenantRecord::App {
                moved_to: record
                    .is_none()
                    .then(|| tenant.apps.moved_out.get(&id).cloned())
                    .flatten(),
                id,
                record: record.map(Box::new),
            }),
    );
    let org_apps: BTreeSet<&AppId> = tenant
        .apps
        .records
        .values()
        .chain(root.apps.records.values())
        .filter(|a| a.org == org)
        .map(|a| &a.app_id)
        .collect();
    let invites_of = |s: &SystemState| -> BTreeMap<String, AppInvite> {
        s.apps
            .app_invites
            .iter()
            .filter(|(_, i)| org_apps.contains(&i.app))
            .map(|(k, i)| (k.clone(), i.clone()))
            .collect()
    };
    out.extend(
        diff_map(&invites_of(root), &invites_of(tenant))
            .into_iter()
            .map(|(key, record)| TenantRecord::AppInvite { key, record }),
    );
    out
}

/// Whether root was handed app `id` by a move that `tenant`, its new organization, holds no trace
/// of: one that went back to a state from before the move did not delete the app.
fn never_came(id: &str, root: &SystemState, tenant: &SystemState) -> bool {
    let by = root.apps.moved_in.get(id);
    by.is_some_and(|by| tenant.apps.moved_in.get(id) != Some(by))
}

/// What root's mirror stands at after one computed against `base` applied: always further on, so
/// a mirror computed before it and applied after is refused, whatever index the group is at.
#[must_use]
pub fn mirrored_after(root: &SystemState, base: u64, through: u64) -> u64 {
    if root.cluster_brings(super::cluster_version::Feature::WaitingMoves) {
        through.max(base.saturating_add(1))
    } else {
        through.max(base)
    }
}

/// Apply a `MirrorTenant` on root: refused for an organization root no longer
/// binds (deleted after the mirror was computed) or binds to another tenant group than
/// `group` (deleted, and its id taken by a new organization, after the mirror was read from
/// the old one's group), and unless computed against the mirror of `org` as it stands
/// (`base`); then each record replaces the mirror's.
///
/// # Errors
/// The organization is deleted, its id is another organization's now, or the mirror was
/// computed against another mirror than this one.
pub fn apply_mirror(
    s: &mut SystemState,
    org: &OrgId,
    group: u64,
    base: u64,
    through: u64,
    records: Vec<TenantRecord>,
) -> Result<(), Rejection> {
    // A mirror computed while the organization lived but committed after its
    // `DeleteOrg` would put its record, apps and invites back on root. Earlier
    // logs applied such a mirror; none is replayed by this release, which
    // follows the rc.41 hard cutover in `.github/upgrade-from`
    // (https://calimero-network.github.io/core/operate/compatibility/#declaring-a-hard-cutover).
    match s.tenant_groups.get(org) {
        None => return Err(MIRROR_OF_DELETED_ORG.into()),
        Some(bound) if *bound != group => return Err(MIRROR_OF_EARLIER_ORG.into()),
        Some(_) => {}
    }
    if s.mirrored.get(org).copied().unwrap_or_default() != base {
        return Err("a stale tenant mirror: computed against another mirror".into());
    }
    for record in records {
        match record {
            TenantRecord::Org { record } => {
                put(&mut s.orgs.records, org.clone(), record.map(|o| *o));
                super::recovery::forget_joint_backup_key(s, org);
            }
            TenantRecord::App {
                id,
                record: None,
                moved_to: Some(to),
            } => {
                // Moved, not deleted: root's half of the move. The app is the
                // target's now (its own mirror brings its record); what root
                // holds for it — its file bytes and compute runs — goes to the
                // target as payer, and its origins, its managers' until now, go.
                // A target root has deleted since holds no app: the app goes,
                // as its `DeleteOrg` would have removed it.
                if !s.apps.records.get(&id).is_some_and(|a| a.org == *org) {
                    continue;
                }
                if !s.tenant_groups.contains_key(to.to()) {
                    s.remove_app(&id);
                    continue;
                }
                let held = s.apps.app_file_bytes.get(&id).copied().unwrap_or(0);
                s.set_app_file_bytes(&id, 0);
                if let Some(a) = s.apps.records.get_mut(&id) {
                    a.org.clone_from(to.to());
                }
                s.set_app_file_bytes(&id, held);
                s.repay_slots(&id);
                s.forget_app_origins(&id);
                s.forget_operator_grants(&Grantee::App(id.clone()));
                if let MovedOut::By { nonce, .. } = to {
                    let _by = s.apps.moved_in.insert(id, nonce);
                }
            }
            TenantRecord::App {
                id,
                record: None,
                moved_to: None,
            } => {
                // Deleted on its tenant: root's own records of it go too.
                if s.apps.records.get(&id).is_some_and(|a| a.org == *org) {
                    s.remove_app(&id);
                    let _known = s.apps.moved_in.remove(&id);
                }
            }
            TenantRecord::App { id, record, .. } => {
                // Only this organization's apps: a mirror never writes another's.
                let held = s.apps.records.get(&id);
                let theirs = held.is_some_and(|a| a.org != *org);
                if theirs || record.as_ref().is_some_and(|a| a.org != *org) {
                    continue;
                }
                // Root's origin index follows the instance, as the tenant's
                // delete, hand-over or upgrade would have kept it on one shard:
                // gone or handed on, its origins go; moved to another package,
                // those of the package it left go.
                let handed_on = match (held, record.as_deref()) {
                    (Some(h), Some(r)) => h.owner != r.owner,
                    (_, None) => true,
                    (None, Some(_)) => false,
                };
                // An instance root holds now counts itself against its deployment's cap: the
                // place its install held goes (`ReserveInstance`).
                if record.is_some() {
                    let _held = s.deployments.instance_reservations.remove(&id);
                }
                let ran_on = held.map(|h| h.group);
                put(&mut s.apps.records, id.clone(), record.map(|a| *a));
                let _known = s.apps.moved_in.remove(&id);
                if let Some(group) = ran_on {
                    s.note_left_group(&id, group);
                }
                s.follow_replicas(&id);
                if handed_on {
                    s.forget_app_origins(&id);
                    s.forget_operator_grants(&Grantee::App(id.clone()));
                } else {
                    s.forget_moved_app_origins(&id);
                }
            }
            TenantRecord::AppInvite { key, record } => put(&mut s.apps.app_invites, key, record),
        }
    }
    let mirrored = mirrored_after(s, base, through);
    let _prev = s.mirrored.insert(org.clone(), mirrored);
    Ok(())
}

/// What a session group's replica lacks of root's records for a command
/// naming `named`: those accounts, as root's directory holds them. A session
/// group replicates nothing else of root (`SyncTenantRoot { session }`).
#[must_use]
pub fn account_diff(
    held: &SystemState,
    root: &SystemState,
    named: &BTreeSet<String>,
) -> Vec<RootRecord> {
    named
        .iter()
        .filter(|id| root.accounts.records.contains_key(*id))
        .filter(|id| {
            held.accounts.records.get(*id).is_none_or(|h| {
                root.accounts
                    .records
                    .get(*id)
                    .is_some_and(|r| !same(&h, &r))
            })
        })
        .map(|id| RootRecord::Account {
            id: id.clone(),
            record: root.accounts.records.get(id).map(Box::new),
        })
        .collect()
}

/// The ids of root's records a command names anywhere in it — accounts (its
/// actor, a guest it grants, an account it hands an app to) and API keys (an
/// upgrade key's consent): what a tenant must hold to judge it.
#[must_use]
pub fn named_accounts(cmd: &super::SystemCmd, root: &SystemState) -> BTreeSet<String> {
    fn walk(v: &serde_json::Value, root: &SystemState, out: &mut BTreeSet<String>) {
        match v {
            serde_json::Value::String(s)
                if root.accounts.records.contains_key(s)
                    || root.accounts.api_keys.values().any(|k| k.key_id == *s) =>
            {
                let _new = out.insert(s.clone());
            }
            serde_json::Value::Array(items) => items.iter().for_each(|i| walk(i, root, out)),
            serde_json::Value::Object(map) => {
                for (k, i) in map {
                    if root.accounts.records.contains_key(k) {
                        let _new = out.insert(k.clone());
                    }
                    walk(i, root, out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    if let Ok(v) = serde_json::to_value(cmd) {
        walk(&v, root, &mut out);
    }
    out
}

/// A sync that one log entry cannot hold.
#[derive(Clone, Copy, Debug)]
pub struct Oversized<'a> {
    pub size: usize,
    /// The one record it carries, when that is a package's: the others go without it.
    pub package: Option<&'a str>,
}

/// Whether `sync` is larger than one log entry.
#[must_use]
pub fn oversized(sync: &SystemCmd) -> Option<Oversized<'_>> {
    let size = super::encode_cmd(sync).map_or(0, |bytes| bytes.len());
    if size <= MAX_ENTRY_BYTES {
        return None;
    }
    let package = match sync {
        SystemCmd::SyncTenantRoot { records, .. } => match records.as_slice() {
            [RootRecord::Package { name, .. }] => Some(name.as_str()),
            _ => None,
        },
        _ => None,
    };
    Some(Oversized { size, package })
}

/// Split `records` into runs that each serialize under [`SYNC_ENTRY_BYTES`]
/// (a record larger than that goes alone).
pub fn chunks<T: Serialize>(records: Vec<T>) -> Vec<Vec<T>> {
    let mut out: Vec<Vec<T>> = Vec::new();
    let mut size = 0;
    for r in records {
        let n = serde_json::to_vec(&r).map_or(0, |b| b.len());
        if out.is_empty() || size + n > SYNC_ENTRY_BYTES {
            out.push(Vec::new());
            size = 0;
        }
        size += n;
        if let Some(last) = out.last_mut() {
            last.push(r);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replica_takes_roots_records_and_refuses_a_stale_sync() {
        let mut root = SystemState::default();
        root.approvals.release_deadlines.insert("1.0.0".into(), 5);
        root.approvals
            .managed_packages
            .insert("p".into(), "did:key:x".into());
        root.packages
            .unbound_publishers
            .insert("did:key:x".into(), 1);
        root.packages.app_names.insert("chat".into(), "p".into());
        let mut tenant = SystemState::default();
        let diff = root_diff(&tenant, &root, "acme", &BTreeSet::new(), true, None);
        assert!(!diff.is_empty());
        apply_sync(&mut tenant, "acme", 0, 9, diff).unwrap();
        assert_eq!(tenant.root_through, 9);
        assert_eq!(tenant.approvals.release_deadlines.get("1.0.0"), Some(&5));
        assert!(
            tenant.operator_manages("p", "did:key:x"),
            "an org's approval is judged there"
        );
        assert_eq!(tenant.packages.app_names.get("chat"), Some(&"p".into()));
        assert!(root_diff(&tenant, &root, "acme", &BTreeSet::new(), true, None).is_empty());
        // Computed against the replica before that sync: refused.
        root.packages.unbound_publishers.clear();
        let stale = root_diff(
            &SystemState::default(),
            &root,
            "acme",
            &BTreeSet::new(),
            true,
            None,
        );
        assert!(apply_sync(&mut tenant, "acme", 0, 12, stale).is_err());
        let fresh = root_diff(&tenant, &root, "acme", &BTreeSet::new(), true, None);
        apply_sync(&mut tenant, "acme", 9, 12, fresh).unwrap();
        assert!(tenant.packages.unbound_publishers.is_empty());
    }

    /// Without the registries (the replica matched them at root's index), a
    /// diff still brings the accounts the command names, and nothing else.
    #[test]
    fn a_diff_without_the_registries_still_brings_the_named_accounts() {
        let mut root = SystemState::default();
        root.approvals.release_deadlines.insert("1.0.0".into(), 5);
        root.accounts.records.insert(
            "bob".into(),
            serde_json::from_value(serde_json::json!({
                "accountId": "bob", "name": "bob", "createdAt": 1, "passkeys": [],
            }))
            .unwrap(),
        );
        let tenant = SystemState::default();
        let named: BTreeSet<String> = ["bob".to_owned()].into();
        let narrow = root_diff(&tenant, &root, "acme", &named, false, None);
        assert!(
            matches!(narrow.as_slice(), [RootRecord::Account { id, .. }] if id == "bob"),
            "{narrow:?}"
        );
        assert!(root_diff(&tenant, &root, "acme", &named, true, None).len() > 1);
    }

    /// A sync keeps the apps a replica noted as moved by another organization's run while root has
    /// that run open, and nothing else of the replica's; it then finds nothing more to bring.
    /// Once root calls the run finished, or has it no more, root's record is taken whole.
    #[test]
    fn a_sync_keeps_what_an_open_run_moved_here() {
        let org = |runs: serde_json::Value| -> Org {
            serde_json::from_value(serde_json::json!({
                "orgId": "pub", "name": "Pub", "members": {}, "teams": {}, "createdAt": 1,
                "upgradeRuns": runs,
            }))
            .unwrap()
        };
        let run = |done: &[&str], failed: serde_json::Value, finished: bool| {
            serde_json::json!({
                "runId": "r", "package": "p", "version": "2.0.0", "by": "a", "startedAt": 1,
                "apps": ["a1", "a2", "a3"], "done": done, "failed": failed, "finished": finished,
            })
        };
        let mut root = SystemState::default();
        let package = serde_json::json!({
            "name": "p", "signerId": "did:key:z", "owner": "a", "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "m", "mpkSize": 1, "source": "upload",
                "services": { "": "b" }, "installedBy": "a", "installedAt": 0, "orgs": ["pub"],
            } },
        });
        let package = serde_json::from_value(package).unwrap();
        let _prev = root.packages.records.insert("p".into(), package);
        let mut tenant = SystemState::default();
        let none = serde_json::json!({});
        let sync = |tenant: &mut SystemState, runs: serde_json::Value, at: u64| {
            let mut root = root.clone();
            let _prev = root.orgs.records.insert("pub".into(), org(runs));
            let diff = |tenant: &_| root_diff(tenant, &root, "acme", &BTreeSet::new(), true, None);
            apply_sync(tenant, "acme", at - 1, at, diff(tenant)).unwrap();
            assert!(diff(tenant).is_empty(), "sync {at} is not the last");
            tenant.orgs.records["pub"].upgrade_runs.clone()
        };
        let open = |done: &[&str], failed| serde_json::json!({ "r": run(done, failed, false) });
        let _first = sync(&mut tenant, open(&[], none.clone()), 1);
        let hold = |tenant: &mut SystemState, moved: &[&str]| {
            let held = tenant.orgs.records.get_mut("pub").unwrap();
            let r = held.upgrade_runs.get_mut("r").unwrap();
            r.done = moved.iter().map(|a| (*a).to_owned()).collect();
            r.failed = [("a3".to_owned(), serde_json::json!("here"))].into();
        };
        // `other` is no app of the run.
        hold(&mut tenant, &["a1", "other"]);
        let failed = serde_json::json!({ "a1": "late" });
        let kept = sync(&mut tenant, open(&["a2"], failed), 2);
        assert_eq!(kept["r"].done, ["a2", "a1"]);
        assert!(kept["r"].failed.is_empty(), "{kept:?}");

        let finished = serde_json::json!({ "r": run(&["a2"], none.clone(), true) });
        let ended = sync(&mut tenant, finished, 3);
        assert_eq!(ended["r"].done, ["a2"]);
        let _again = sync(&mut tenant, open(&[], none), 4);
        hold(&mut tenant, &["a1"]);
        assert!(sync(&mut tenant, serde_json::json!({}), 5).is_empty());
    }

    /// A tenant gets a package's releases with their names and without the rest of their metadata,
    /// and one that holds them whole, from an earlier release, is sent nothing.
    #[test]
    fn a_tenant_keeps_of_a_releases_metadata_its_name() {
        let mut root = SystemState::default();
        let record: PackageRecord = serde_json::from_value(serde_json::json!({
            "name": "p", "signerId": "did:key:z", "owner": "a", "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "m", "mpkSize": 1, "source": "upload",
                "services": { "": "b" }, "installedBy": "a", "installedAt": 0,
                "metadata": { "name": "P", "icon": "i", "guide": "g" },
            } },
        }))
        .unwrap();
        let _prev = root.packages.records.insert("p".into(), record.clone());
        let mut tenant = SystemState::default();
        let diff = |tenant: &_| root_diff(tenant, &root, "acme", &BTreeSet::new(), true, None);
        let first = diff(&tenant);
        apply_sync(&mut tenant, "acme", 0, 1, first).unwrap();
        let kept = &tenant.packages.records["p"].versions["1.0.0"];
        assert_eq!(kept.metadata, serde_json::json!({ "name": "P" }));
        assert_eq!(kept.services, record.versions["1.0.0"].services);
        assert!(diff(&tenant).is_empty());
        let _whole = tenant.packages.records.insert("p".into(), record);
        assert!(diff(&tenant).is_empty());
    }

    /// With the accounts root changed since the replica last matched it known, a diff reads
    /// only those of the organization's members: a changed member's account reaches the
    /// tenant, an unchanged member's is not read (here it differs, and is still left), and a
    /// changed account of someone else is not brought.
    #[test]
    fn a_diff_reads_only_the_members_accounts_root_changed() {
        let account = |id: &str, name: &str| -> crate::types::Account {
            serde_json::from_value(serde_json::json!({
                "accountId": id, "name": name, "createdAt": 1, "passkeys": [],
            }))
            .unwrap()
        };
        let mut root = SystemState::default();
        let mut tenant = SystemState::default();
        let org: crate::types::Org = serde_json::from_value(serde_json::json!({
            "orgId": "acme", "name": "Acme", "members": { "alice": "owner", "bob": "member" },
            "teams": {}, "createdAt": 1,
        }))
        .unwrap();
        let _prev = tenant.orgs.records.insert("acme".into(), org);
        for id in ["alice", "bob", "carol"] {
            let _new = root.accounts.records.insert(id.into(), account(id, "old"));
            let _new = tenant
                .accounts
                .records
                .insert(id.into(), account(id, "old"));
        }
        let _new = root
            .accounts
            .records
            .insert("alice".into(), account("alice", "new"));
        let _new = root
            .accounts
            .records
            .insert("bob".into(), account("bob", "new"));
        let _new = root
            .accounts
            .records
            .insert("carol".into(), account("carol", "new"));
        let changed: BTreeSet<String> = ["bob".to_owned(), "carol".to_owned()].into();
        let diff = root_diff(
            &tenant,
            &root,
            "acme",
            &BTreeSet::new(),
            false,
            Some(&changed),
        );
        assert!(
            matches!(diff.as_slice(), [RootRecord::Account { id, .. }] if id == "bob"),
            "{diff:?}"
        );
        // Not knowing what changed, every member's account is read.
        let all = root_diff(&tenant, &root, "acme", &BTreeSet::new(), false, None);
        assert_eq!(all.len(), 2, "{all:?}");
    }

    /// A tenant keeps each member's tenant view of their account (`Account::tenant_view`):
    /// a diff brings the view, not the labels, times and aliases only root serves, and a
    /// change to those alone brings nothing.
    #[test]
    fn a_tenant_keeps_the_tenant_view_of_a_members_account() {
        let mut root = SystemState::default();
        let mut account: crate::types::Account = serde_json::from_value(serde_json::json!({
            "accountId": "bob", "name": "bob", "createdAt": 1, "passkeys": [],
            "aliases": { "chat": "app-1" }, "passkeyLabels": { "c1": "laptop" },
        }))
        .unwrap();
        let _new = root.accounts.records.insert("bob".into(), account.clone());
        let mut tenant = SystemState::default();
        let named: BTreeSet<String> = ["bob".to_owned()].into();
        let diff = root_diff(&tenant, &root, "acme", &named, false, None);
        apply_sync(&mut tenant, "acme", 0, 1, diff).unwrap();
        let held = tenant.accounts.records.get("bob").unwrap();
        assert!(held.aliases.is_empty() && held.passkey_labels.is_empty());
        assert_eq!(held.name, "bob");

        let _prev = account.passkey_labels.insert("c1".into(), "phone".into());
        let _new = root.accounts.records.insert("bob".into(), account.clone());
        assert!(root_diff(&tenant, &root, "acme", &named, false, None).is_empty());
        account.name = "Bob".into();
        let _new = root.accounts.records.insert("bob".into(), account);
        assert_eq!(
            root_diff(&tenant, &root, "acme", &named, false, None).len(),
            1
        );
    }

    #[test]
    fn records_split_under_the_entry_bound() {
        let big = "x".repeat(SYNC_ENTRY_BYTES / 3);
        let runs = chunks(vec![big.clone(), big.clone(), big.clone(), big]);
        assert_eq!(runs.len(), 2);
        assert!(chunks(Vec::<String>::new()).is_empty());
    }
}

#[cfg(test)]
mod root_view_tests {
    use serde_json::json;

    use super::super::state_caps::json_bytes;
    use super::same_size;

    /// Root's stand-in for an organization's metadata has exactly its size, so
    /// another tenant's per-account metadata bound counts it the same.
    #[test]
    fn the_stand_in_has_the_metadata_size() {
        for v in [
            json!(null),
            json!(7),
            json!(42),
            json!("é"),
            json!({ "name": "Acme", "logo": "x".repeat(300), "nested": [1, 2, { "a": null }] }),
        ] {
            assert_eq!(json_bytes(&same_size(&v)), json_bytes(&v), "{v}");
        }
    }
}
