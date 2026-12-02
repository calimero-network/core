# System state at scale: memory, snapshots and which nodes hold what

Status: proposal. Part of [control plane at scale](control-plane-at-scale.md); follows
[quiet groups](quiet-groups.md), which took the CPU cost of many idle groups away.

The target is 1M people and 20k organizations on a cluster that starts with 3 nodes and grows
to 100. What is left between today's control plane and that target is no longer CPU or log
throughput, it is **state**: how much each node holds, how much a snapshot re-seals, and what
a new node must receive before it serves.

## Where the state is today

- **Root** (group 1) holds the fleet, apps, bundles and releases, accounts and their
  credentials, API keys, recovery keys, delegations, invites, quotas, governance and the
  directory of organizations. Sessions moved to the session groups; organizations' own
  records to their tenant groups.
- **Tenant groups** (one per organization) hold the organization's members, roles, teams,
  grants and its apps' records, plus a replica of the root records they read.
- **Session groups** (`SESSION_SHARDS`, 4) hold live and exchanged refresh tokens.

Each of them is a `SystemMachine` with `IN_MEMORY = true`: the whole `SystemState` lives in
memory, about 560 places in the node read it through `Node::sys(|s| ...)`, and every snapshot
(every `snapshot_every` = 1,000 applied entries) serializes the whole state into **one row**
(`CHECKPOINT_KEY`) that a joining replica receives and deserializes whole.

**Every node holds every group.** Placement ([replication](https://calimero-network.github.io/core/protocol/replication/#removing-nodes),
`placement::family_voters`) puts each tenant and session group on three voters, but every
other system member joins it as a learner (`Node::add_system_learners`), so each node can read
any organization locally. Voting and leadership spread across the fleet; memory and apply work
do not. Adding nodes does not lower what each one holds.

## Measured

`cargo bench -p calimero-node --bench scale_load -- --orgs 100 --users 1000
--project-users 300000` (release, three nodes in one process; root's state measured, then
projected by copying each person's records under new ids):

| | 1,100 accounts (measured) | 300,000 accounts (projected) | 1,000,000 (linear) |
|---|---|---|---|
| Root snapshot | 1.1 MiB | 219 MiB | ~730 MiB |
| Serialize (write) | 4 ms | 1.05 s | ~3.5 s |
| Deserialize (read) | 6 ms | 1.54 s | ~5 s |
| Memory for one copy of root | | 1.34 GiB | ~4.5 GiB |

Per node, at 1M people, before any organization's state: about 4.5 GiB for root, and a 3.5 s
whole-state serialization (with its own transient copy) every 1,000 root entries, which at a
sign-up rush is every few minutes. A new node receives ~730 MiB for root and deserializes it in
~5 s, plus every tenant group, before it serves.

Not measured yet: the tenant groups' share at 20k organizations, and which of root's
collections dominate per account (the account record, its credentials, `activity`). The
`/ops/groups` (`stateBytes`) and `calimero_system_family_state_bytes` series show both on a
real cluster.

## What to do, in order

Each step stands alone and is measured before the next.

### 1. Size-aware snapshots for system groups (configuration)

`--snapshot-scale-bytes` already exists and is off: with it, a group snapshots every
`1000 * clamp(state_bytes / scale, 1, 64)` entries instead of every 1,000. Set for Cloud
clusters (mdma's node config), a 730 MiB root with a 16 MiB scale re-seals every ~45,000
entries instead of every 1,000. Cost: a longer log to keep and to replay on restart. No code.

### 2. Root's state as rows, not one checkpoint (calimero-log + node)

Keep `SystemState` in memory as the read model, so the 560 readers do not change, but persist
it as one row per record (per account, per app, per organization...) instead of one row for
the whole state:

- `apply` writes the rows of the records the entry changed, in the same batch as the applied
  index, as a disk machine does. The records an entry changes are tracked by the collections
  themselves: the large maps become a `Tracked` map that notes each key inserted, changed
  (`get_mut`, `entry`) or removed, and `apply` drains the notes into `StateTx` writes.
- A snapshot is then a disk machine's: streamed from a RocksDB view, frame by frame, never
  serialized whole in memory, and the snapshot cadence's own cost falls to nearly nothing.
- A restart reads the rows back into memory (no log replay); a joining node installs rows.
- Rollout: the row form is a new snapshot shape. A leader writes it only from the cluster
  version that brings a feature for it; `restore` reads both the old checkpoint and the rows.
  `SNAPSHOT_FORMAT` and `STORE_FORMAT` move with a reader for the old shape and a test that
  reads it ([compatibility](https://calimero-network.github.io/core/operate/compatibility/)).

This removes the serialization pauses and the transient copy, and lets snapshots and backups
stream. It does not lower the memory each node holds: that is step 3.

### 3. Only a group's replicas hold it (node)

Stop adding every system member to every tenant and session group as a learner. A tenant group
lives on its three placed voters (plus learners only where a move needs one). Then a node holds
about `3/N` of the organizations' state: on 3 nodes all of it, on 30 nodes a tenth.

What changes:

- **Reads of an organization's records on a node that does not hold it** go to a member, as
  an app's calls already go to the app's replicas: `org_fresh` and the routes that read a
  tenant forward the request (or fetch the records they need at a read index) to one of the
  group's members. The access checks a request makes (`gate`, `principal`) need the
  organization's members and roles: these become one round trip to a member for a node outside
  the group, cached per request.
- **Root's mirror of each tenant** (`system/tenant_sync.rs`) stays: root still knows every
  organization, its group and its voters, so any node can route.
- **mdma** sends a client to a node that holds its organization where it can (the
  `/ops/groups` and placement reads say which), so most requests need no forward.

This is the step that makes the control plane horizontal: adding nodes lowers what each holds.
It is the largest of the four; a design of its own comes before code.

### 4. Accounts out of root (node)

With step 3 in place, move accounts and their credentials into their own placed groups (by a
hash of the account id, in ranges that split as they grow, as
[control plane at scale](control-plane-at-scale.md) describes), so root keeps only cluster-wide
records: the fleet, apps directory, releases, governance. Root's ~4.5 GiB at 1M people then
spreads over the cluster like the organizations' state.

## What this does not change

- Safety and authority: every group still judges its entries on every replica from its log
  alone ([system group](https://calimero-network.github.io/core/protocol/system-group/)).
- App groups: already on their replicas only, with their state on disk.

## Open questions

- Step 3's read path: forward the whole request to a member, or fetch the records it needs and
  judge locally. Forwarding is simpler and keeps one code path; fetching keeps the request on
  the node the client attested to.
- Whether a few groups (governance, the operator's) should stay on every node as now.
- How much of root per account is `activity` (a bounded log per account) against the account
  itself; if it dominates, moving it to its own rows or groups comes before step 4.
