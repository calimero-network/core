//! System commands for the fleet: nodes, quotas, pools, genesis, the cluster version.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//!
//! This area owns its tables ([`Fleet`]): the nodes, their pools and epochs, the price table, whether joint accounts are on, the cluster's and each payer's quotas and the operator's key.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

use super::cluster_version::Feature;
#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;
use crate::limits::MAX_JOB_SLOTS;

/// The operator's prices, in micro-units of the billing currency per unit.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PriceTable {
    /// Strictly increasing; a run records the version it was admitted under.
    pub version: u64,
    /// Fuel one vCPU-second is worth, about 1e9.
    pub fuel_per_vcpu_second: u64,
    pub vcpu_second: u64,
    pub gib_second: u64,
    /// Stored now, used once connectors exist.
    pub connector_gib: u64,
    pub storage_gib_month: u64,
    pub egress_gib: u64,
}

impl PriceTable {
    /// A table prices fuel in vCPU-seconds, so the rate cannot be zero.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.fuel_per_vcpu_second != 0
    }
}

/// The fleet area's tables. [`SystemState`] holds them flattened (`fleet`), so the state's rows
/// and its JSON are what they were when these were its own fields: each keeps its row name.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fleet {
    /// Per-payer quota overrides; left out when empty.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub org_quotas: TrackedMap<String, OrgQuotas>,
    /// Job node pools by name; left out when empty (one legacy pool).
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub pools: Tracked<BTreeMap<String, PoolConfig>>,
    /// The operator's prices; left out until set.
    #[serde(default, skip_serializing_if = "rows::skip::none")]
    pub price_table: Tracked<Option<PriceTable>>,
    /// Whether accounts may make joint accounts; left out, which is off, until the operator says.
    #[serde(default, skip_serializing_if = "rows::skip::none")]
    pub joint_accounts_allowed: Tracked<Option<bool>>,
    #[serde(deserialize_with = "number_keys")]
    pub nodes: Tracked<BTreeMap<u64, NodeRecord>>,
    /// Nodes the operator removed (`RemoveNode`): registered again only by
    /// the operator (`/ops/nodes`).
    #[serde(default)]
    pub removed_nodes: Tracked<std::collections::BTreeSet<u64>>,
    /// Nodes being drained for their removal (`DrainNode`): placement picks none of them, an app
    /// may be moved onto the others however few they are, and
    /// the tenant and session groups that vote on one move off it. Registering the node again
    /// or removing it ends the drain.
    #[serde(default, skip_serializing_if = "rows::skip::empty_set")]
    pub draining_nodes: Tracked<std::collections::BTreeSet<u64>>,
    /// Moves with every registration and removal of a node id, so what a
    /// node kept about an id (an attestation) is dropped when the id changes.
    #[serde(default, deserialize_with = "number_keys")]
    pub node_epoch: Tracked<BTreeMap<u64, u64>>,
    #[serde(default)]
    pub quotas: Tracked<Quotas>,
    /// The operator's verify key, recorded at genesis: what the operator's
    /// decisions are signed with.
    #[serde(default)]
    pub operator_key: Tracked<Option<crate::proof::OperatorKey>>,
}

/// Read a map keyed by node id whose keys may come as strings: JSON writes every map key as
/// one, and a `#[serde(flatten)]` struct's fields reach their own deserializer through serde's
/// buffer, which hands JSON's keys on as strings where the field's own `Deserialize` would have
/// read them as numbers.
fn number_keys<'de, D, V>(d: D) -> Result<Tracked<BTreeMap<u64, V>>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct Id(u64);
    impl<'de> Deserialize<'de> for Id {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct Visit;
            impl serde::de::Visitor<'_> for Visit {
                type Value = u64;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a node id, as a number or a string")
                }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<u64, E> {
                    Ok(v)
                }
                fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<u64, E> {
                    u64::try_from(v).map_err(E::custom)
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<u64, E> {
                    v.parse().map_err(E::custom)
                }
            }
            d.deserialize_any(Visit).map(Id)
        }
    }
    let map = BTreeMap::<Id, V>::deserialize(d)?;
    Ok(Tracked::new(
        map.into_iter().map(|(Id(k), v)| (k, v)).collect(),
    ))
}

impl Fleet {
    /// Goes up with every registration and removal of a node.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.node_epoch.values().sum()
    }

    /// Read `store`: each field as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.org_quotas = TrackedMap::load(store, "org_quotas");
        self.pools = Tracked::load(store, "pools");
        self.price_table = Tracked::load(store, "price_table");
        self.joint_accounts_allowed = Tracked::load(store, "joint_accounts_allowed");
        self.nodes = Tracked::load(store, "nodes");
        self.removed_nodes = Tracked::load(store, "removed_nodes");
        self.draining_nodes = Tracked::load(store, "draining_nodes");
        self.node_epoch = Tracked::load(store, "node_epoch");
        self.quotas = Tracked::load(store, "quotas");
        self.operator_key = Tracked::load(store, "operator_key");
    }

    /// Hand what changed to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.org_quotas.flush("org_quotas", store);
        self.pools.flush("pools", store);
        self.price_table.flush("price_table", store);
        self.joint_accounts_allowed
            .flush("joint_accounts_allowed", store);
        self.nodes.flush("nodes", store);
        self.removed_nodes.flush("removed_nodes", store);
        self.draining_nodes.flush("draining_nodes", store);
        self.node_epoch.flush("node_epoch", store);
        self.quotas.flush("quotas", store);
        self.operator_key.flush("operator_key", store);
    }

    /// Every row of these fields, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.org_quotas.write_all("org_quotas", out);
        self.pools.write("pools", out);
        self.price_table.write("price_table", out);
        self.joint_accounts_allowed
            .write("joint_accounts_allowed", out);
        self.nodes.write("nodes", out);
        self.removed_nodes.write("removed_nodes", out);
        self.draining_nodes.write("draining_nodes", out);
        self.node_epoch.write("node_epoch", out);
        self.quotas.write("quotas", out);
        self.operator_key.write("operator_key", out);
    }
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// A node registered again with another role.
const ROLE_FIXED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a node's role is fixed: remove it first",
);
/// A node registered at an address another node holds.
const ADDRESS_TAKEN: Rejection =
    Rejection::new(RejectionKind::Rejected, "another node has that address");
/// A node removed while an app keeps a replica on it.
const NODE_KEEPS_A_REPLICA: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app still keeps a replica on that node; move it first",
);
/// A node drained with apps on it while every other replica node is on its way out.
const NO_NODE_STAYS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "no other replica node would be left to take the apps",
);
/// A node removed on a check of the other nodes that a later registration or removal outdated.
const FLEET_CHANGED: Rejection = Rejection::new(
    RejectionKind::FleetChanged,
    "FLEET_CHANGED: another node was registered or removed meanwhile; try again",
);
/// A node removed while a group founded with its vote is not formed.
const GROUP_NOT_FORMED: Rejection = Rejection::new(
    RejectionKind::FleetChanged,
    "FLEET_CHANGED: a group that starts with that node's vote is not formed yet; try again",
);
/// A node removed that the fleet does not hold.
const NO_SUCH_NODE: Rejection = Rejection::new(RejectionKind::Rejected, "no such node");
/// A job node's slots outside 1 to [`MAX_JOB_SLOTS`].
const BAD_SLOTS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a job node takes between 1 and 64 runs at once",
);
/// Slots reported for a registration the node has since replaced.
const STALE_REGISTRATION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the node was registered again since that report",
);
/// A node registered, or founded, with slots: only an attested job node's report sets them.
const SLOTS_NOT_GIVEN: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a node's slots come from its attestation, never its registration",
);
/// A payer's quotas named with no payer or more than [`MAX_PAYER_BYTES`].
const BAD_PAYER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a payer is named, in at most 128 bytes",
);
/// A second genesis, or one after an account exists.
const GOVERNANCE_FIXED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the cluster's governance is fixed at genesis",
);
/// An operator key that is not 32 bytes of hex.
const BAD_OPERATOR_KEY: Rejection =
    Rejection::new(RejectionKind::Rejected, "an operator key is 32 bytes, hex");
/// Judge the proof a command of this area carries ([`super::authorize`]):
/// every change to the fleet carries the operator's signature.
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::RegisterNode { node, proof } => {
            proofs.operator_signed(proof, "__register_node", &|a| {
                *a == register_node_args(node)
            })
        }
        SystemCmd::RemoveNode { id, proof, .. } => {
            proofs.operator_signed(proof, "__remove_node", &|a| *a == json!({ "id": id }))
        }
        // The removal's own signature, judged as `RemoveNode` judges it but not spent: the
        // `RemoveNode` that ends this removal spends it, so the operator signs once.
        SystemCmd::DrainNode { id, proof, .. } => {
            let (statement, _unspent) = proofs.fresh_operator(proof)?;
            proofs.states(&statement, "cluster", "__remove_node", &|args| {
                args == &json!({ "id": id })
            })?;
            Ok(None)
        }
        SystemCmd::SetQuotas { quotas, proof } => {
            proofs.operator_signed(proof, "__set_quotas", &|a| {
                *a == json!({ "quotas": quotas })
            })
        }
        SystemCmd::SetOrgQuotas {
            payer,
            quotas,
            proof,
        } => proofs.operator_signed(proof, "__set_org_quotas", &|a| {
            *a == json!({ "payer": payer, "quotas": quotas })
        }),
        SystemCmd::SetPools { pools, proof } => {
            proofs.operator_signed(proof, "__set_pools", &|a| *a == json!({ "pools": pools }))
        }
        SystemCmd::SetPriceTable { table, proof } => {
            proofs.operator_signed(proof, "__set_price_table", &|a| {
                *a == json!({ "table": table })
            })
        }
        SystemCmd::SetJointAccounts { allowed, proof } => {
            proofs.operator_signed(proof, "__set_joint_accounts", &|a| {
                *a == json!({ "allowed": allowed })
            })
        }
        _ => Ok(None),
    }
}

/// What the operator signs to register a node: its role only when not a
/// replica, its pool only when set.
fn register_node_args(node: &NodeRecord) -> Value {
    let mut args = json!({ "id": node.id, "addr": node.addr, "zone": node.zone });
    if node.role != NodeRole::Replica {
        args["role"] = json!(node.role);
    }
    if !node.pool.is_empty() {
        args["pool"] = json!(node.pool);
    }
    args
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::RegisterNode { node, .. } => register_node(state, node),
        SystemCmd::SetPriceTable { table, .. } => set_price_table(state, table),
        SystemCmd::SetJointAccounts { allowed, .. } => {
            *state.fleet.joint_accounts_allowed = Some(allowed);
            Ok(Value::Null)
        }
        SystemCmd::RemoveNode {
            id, fleet_version, ..
        } => remove_node(state, id, fleet_version),
        SystemCmd::DrainNode {
            id, before_moves, ..
        } => drain_node(state, id, before_moves),
        SystemCmd::SetJobNodeSlots { id, epoch, slots } => {
            set_job_node_slots(state, id, epoch, slots)
        }
        SystemCmd::SetQuotas { quotas, .. } => {
            *state.fleet.quotas = quotas;
            state.grant_runs();
            Ok(Value::Null)
        }
        SystemCmd::SetOrgQuotas { payer, quotas, .. } => set_org_quotas(state, payer, quotas),
        SystemCmd::SetPools { pools, .. } => set_pools(state, pools),
        SystemCmd::Genesis {
            governance,
            release,
            operator_key,
            nodes,
        } => genesis(state, governance, release, operator_key, nodes),
        SystemCmd::SetClusterVersion { version, nodes } => {
            let before = state.cluster_brings(cluster_version::Feature::DeploymentQuotaPayer);
            let applied = cluster_version::apply(state, version, &nodes)?;
            if !before && state.cluster_brings(cluster_version::Feature::DeploymentQuotaPayer) {
                state.requota();
            }
            Ok(applied)
        }
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached fleet::apply"),
    }
}

/// Register a node (again): its role fixed, its address its own; a new epoch
/// for its id, and no longer removed.
fn register_node(state: &mut SystemState, node: NodeRecord) -> Result<Value, Rejection> {
    if node.slots != 0 {
        return Err(SLOTS_NOT_GIVEN);
    }
    if state
        .fleet
        .nodes
        .get(&node.id)
        .is_some_and(|known| known.role != node.role)
    {
        return Err(ROLE_FIXED);
    }
    let addr = normalize_addr(&node.addr);
    if state
        .fleet
        .nodes
        .values()
        .any(|other| other.id != node.id && normalize_addr(&other.addr) == addr)
    {
        return Err(ADDRESS_TAKEN);
    }
    *state.fleet.node_epoch.entry(node.id).or_default() += 1;
    let _was = state.fleet.removed_nodes.remove(&node.id);
    let _undrained = state.fleet.draining_nodes.remove(&node.id);
    let _prev = state.fleet.nodes.insert(node.id, node);
    state.grant_runs();
    Ok(Value::Null)
}

/// Record a job node's reported slots: for its current registration, within [`MAX_JOB_SLOTS`].
fn set_job_node_slots(
    state: &mut SystemState,
    id: u64,
    epoch: u64,
    slots: u32,
) -> Result<Value, Rejection> {
    if slots == 0 || slots as usize > MAX_JOB_SLOTS {
        return Err(BAD_SLOTS);
    }
    if state.fleet.node_epoch.get(&id).copied().unwrap_or(0) != epoch {
        return Err(STALE_REGISTRATION);
    }
    let node = state
        .fleet
        .nodes
        .get_mut(&id)
        .filter(|n| n.role == NodeRole::Job)
        .ok_or(NO_SUCH_NODE)?;
    node.slots = slots;
    state.grant_runs();
    Ok(Value::Null)
}

/// Set the price table: a valid one, the next version.
fn set_price_table(state: &mut SystemState, table: PriceTable) -> Result<Value, Rejection> {
    if !table.is_valid() {
        return Err(BAD_PRICES.into());
    }
    if table.version != state.fleet.price_table.map_or(0, |current| current.version) + 1 {
        return Err(PRICE_VERSION.into());
    }
    *state.fleet.price_table = Some(table);
    Ok(Value::Null)
}

/// Remove a node no app keeps a replica on; a new epoch for its id. One removed already stays
/// as it is, once the cluster version brings [`Feature::RepeatedRemovals`]; from then on any
/// other goes only on a check made on this very fleet (`checked`).
fn remove_node(state: &mut SystemState, id: u64, checked: Option<u64>) -> Result<Value, Rejection> {
    if state
        .apps
        .records
        .values()
        .any(|app| app.replicas.contains(&id))
    {
        return Err(NODE_KEEPS_A_REPLICA);
    }
    let judged = state.cluster_brings(Feature::RepeatedRemovals);
    if judged && state.fleet.removed_nodes.contains(&id) {
        return Ok(Value::Null);
    }
    if !state.fleet.nodes.contains_key(&id) {
        return Err(NO_SUCH_NODE);
    }
    if judged && checked != Some(state.fleet.version()) {
        return Err(FLEET_CHANGED);
    }
    let founds = |(group, voters): (&u64, &Vec<u64>)| {
        voters.contains(&id)
            && !state.formed_groups.contains(group)
            && state.is_family_group(*group)
    };
    if judged && state.founding.iter().any(founds) {
        return Err(GROUP_NOT_FORMED);
    }
    let _gone = state.fleet.nodes.remove(&id);
    *state.fleet.node_epoch.entry(id).or_default() += 1;
    let _new = state.fleet.removed_nodes.insert(id);
    let _drained = state.fleet.draining_nodes.remove(&id);
    state.grant_runs();
    Ok(Value::Null)
}

/// Mark a registered node draining (`DrainNode`); marking it again changes nothing. Refused,
/// as its removal would be, while an app keeps a replica on it, unless it is drained so its apps
/// can move off it (`before_moves`): then only where another replica node stays to take them.
fn drain_node(state: &mut SystemState, id: u64, before_moves: bool) -> Result<Value, Rejection> {
    if !state.fleet.nodes.contains_key(&id) {
        return Err(NO_SUCH_NODE);
    }
    if before_moves {
        if !state.staying_nodes().any(|other| other != id) {
            return Err(NO_NODE_STAYS);
        }
    } else if state
        .apps
        .records
        .values()
        .any(|app| app.replicas.contains(&id))
    {
        return Err(NODE_KEEPS_A_REPLICA);
    }
    let _new = state.fleet.draining_nodes.insert(id);
    Ok(Value::Null)
}

/// Set (or, with every field cleared, drop) a payer's quota override, within
/// [`MAX_ORG_QUOTAS`] overrides.
fn set_org_quotas(
    state: &mut SystemState,
    payer: String,
    quotas: OrgQuotas,
) -> Result<Value, Rejection> {
    if payer.is_empty() || payer.len() > MAX_PAYER_BYTES {
        return Err(BAD_PAYER);
    }
    // Only an existing `account:{id}` payer's `max_orgs` is ever read.
    if quotas.max_orgs.is_some()
        && !payer
            .strip_prefix("account:")
            .is_some_and(|id| state.accounts.records.contains_key(id))
    {
        return Err(UNKNOWN_ACCOUNT);
    }
    // Read for an organization alone: for any other payer it would silently do nothing.
    if quotas.uncompressed_backups.is_some() && !state.tenant_groups.contains_key(&payer) {
        return Err(NO_SUCH_ORG);
    }
    if !state.fleet.org_quotas.contains_key(&payer)
        && state.fleet.org_quotas.len() >= MAX_ORG_QUOTAS
    {
        return Err(Rejection::quota("org quota overrides"));
    }
    if quotas == OrgQuotas::default() {
        let _gone = state.fleet.org_quotas.remove(&payer);
    } else {
        let _prev = state.fleet.org_quotas.insert(payer, quotas);
    }
    state.grant_runs();
    Ok(Value::Null)
}

/// Set the pools: within the bounds, and never dropping a pool that still has
/// job nodes or runs.
fn set_pools(
    state: &mut SystemState,
    pools: BTreeMap<String, PoolConfig>,
) -> Result<Value, Rejection> {
    if pools.len() > MAX_POOLS
        || pools
            .keys()
            .any(|name| name.is_empty() || name.len() > MAX_POOL_NAME_BYTES)
    {
        return Err(BAD_POOLS.into());
    }
    let in_use = state
        .fleet
        .pools
        .keys()
        .filter(|name| !pools.contains_key(*name))
        .find(|name| pool_in_use(state, name));
    if in_use.is_some() {
        return Err(POOL_IN_USE.into());
    }
    *state.fleet.pools = pools;
    state.grant_runs();
    Ok(Value::Null)
}

/// Whether a job node is in the pool or a run slot is placed in it.
fn pool_in_use(state: &SystemState, name: &str) -> bool {
    state
        .job_nodes()
        .any(|node| SystemState::node_pool(node) == name)
        || state
            .compute
            .runs
            .values()
            .flat_map(BTreeMap::values)
            .any(|slot| state.slot_pool(slot) == name)
}

/// The cluster's genesis, once and before any account: its governance, the
/// operator's key, the nodes it starts with, and the cluster version every
/// 1.0 node supports ([`cluster_version::GENESIS_CLUSTER_VERSION`]).
fn genesis(
    state: &mut SystemState,
    governance: Governance,
    release: Option<String>,
    operator_key: Option<crate::proof::OperatorKey>,
    nodes: Vec<NodeRecord>,
) -> Result<Value, Rejection> {
    if state.governance.is_some() || !state.accounts.records.is_empty() {
        return Err(GOVERNANCE_FIXED);
    }
    if let Some(key) = &operator_key {
        hex32(&key.key).ok_or(BAD_OPERATOR_KEY)?;
    }
    if nodes.iter().any(|n| n.slots != 0) {
        return Err(SLOTS_NOT_GIVEN);
    }
    *state.fleet.operator_key = operator_key;
    if governance.releases == Authority::Operator {
        *state.approvals.operator_releases = release.into_iter().collect();
    }
    *state.governance = Some(governance.clone());
    for node in nodes {
        let _prev = state.fleet.nodes.insert(node.id, node);
    }
    if state.cluster_version.is_none() {
        *state.cluster_version = Some(cluster_version::GENESIS_CLUSTER_VERSION.to_owned());
    }
    Ok(json!({ "governance": governance }))
}
