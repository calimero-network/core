# System state at scale: what each node holds

Status: proposal for what remains. Part of [control plane at scale](control-plane-at-scale.md).

The target is 1M people and 20k organizations on a cluster that starts with 3 nodes and grows
to 100. CPU and log throughput are no longer what limits the control plane
([quiet groups](quiet-groups.md) took away the cost of idle groups). What remains is how much
state each node holds and applies.

## Where it stands

- **The system state is rows** ([calimero-network/core#5725](https://github.com/calimero-network/core/pull/5725);
  [storage](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-rows)).
  The collections that grow with people (accounts, passkeys, activity, sessions, used proofs)
  are one row per entry, read from the store when asked for, never held whole in memory. A
  restart reads only the small fields (about 35 ms at 100,000 people, against ~500 ms of
  decoding plus a log replay before); a snapshot streams the rows.
- **Every organization is its own row** (`(orgs, "m", org)`, a `TrackedMap`), and its members,
  capabilities and member metadata are maps of their own (`orgMembers`, `orgCapabilities`,
  `orgMemberMetadata`): held decoded in memory, since many readers walk them, but an entry
  writes only the keys it changed, so a membership change writes the member's row. At 20,000
  organizations with 100,000 memberships, a membership change wrote 9.1 MB (the whole map,
  73 ms to encode) when every organization was one row.

Root before #5725, projected by `scale_load` to 300,000 accounts: a 219 MiB checkpoint, 1.05 s
to write and 1.54 s to read, 1.34 GiB in memory for one copy. Those costs are gone; the rows
need measuring again on a real cluster (`/ops/groups`' `stateBytes`,
`calimero_system_family_state_bytes`).

## What every node still does

**Every node holds every group.** Placement
([replication](https://calimero-network.github.io/core/protocol/replication/#removing-nodes),
`placement::family_voters`) puts each tenant and session group on three voters, but every
other system member joins it as a learner (`Node::add_system_learners`), so any node reads any
organization locally. Voting and leadership spread across the fleet; disk and apply work do
not. Adding nodes does not lower what each one stores and applies. With the state on disk
that is cheap at 3 to 10 nodes; at 100 it is every node applying every organization's writes.

## What to do, in order

### 1. Size-aware snapshots for system groups (configuration)

Done: a group snapshots only when it needs to, to cut its log, which it does once that takes a
fifth of the state (4 to 256 MiB), so a large root streams its rows less often. No Cloud
configuration is needed; `--snapshot-scale-bytes 0` goes back to a snapshot every 1,000 entries.

### 2. An index of sessions by account

Revoking all of an account's sessions scans every session of the shard. An index by account,
kept as rows beside the sessions, makes it read only that account's.

### 3. Only a group's replicas hold it

Designed in [an organization's group held only where it is used](organizations-on-their-replicas.md).
Stop adding every system member to every tenant group as a learner: a tenant group lives on its
three placed voters and on the nodes that host its apps (which read it on every run), so a node
holds and applies about `3/N` of the organizations, not all of them (about 1.5 GB of Raft cores
alone at 20,000 organizations).

- A node holding no copy asks the tenant's leader a typed question (a role, a standing, an
  invite, the record) at a read index (`internal/org-read`), cached for the read lease; writes
  are forwarded as now. Decided over forwarding the whole request: judgments stay where they
  are made, only the facts move.
- Root records each group's voters (`group_voters`), so any node knows whom to ask; root's
  mirror stays.
- mdma sends a client to a node that holds its organization where it can, so most requests
  need no hop.
- On from genesis in 1.0.0 (it shipped behind `TenantsOnReplicas` before the 1.0 cutover).

### 4. Accounts in their own placed groups

With step 3 in place, move accounts and their credentials out of root into groups placed like
tenant groups (by a hash of the account id, in ranges that split as they grow), so root keeps
only cluster-wide records.

## What this does not change

- Safety and authority: every group still judges its entries on every replica from its log
  alone ([system group](https://calimero-network.github.io/core/protocol/system-group/)).
- App groups: already on their replicas only, their state on disk.
