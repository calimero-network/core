# Design: the control plane at 1M users and 20k organizations

Status: **proposed**. It follows
[system-group placement](system-group-placement.md) (tenant and session groups on three voters
placed across the fleet) and the [sharding note](system-group-sharding.md) (root, a tenant
group per organization, session groups).

## The target and the constraints

- **Target:** 1M users and 20k organizations per cluster.
- **Clusters start with three nodes** and grow over time.
- **Every cluster starts fresh.** Each change below can set its layout when a cluster is
  created, behind a cluster-version feature, with no migration of an earlier layout.
- **No test environment.** Capacity is measured once deployed, with the control plane's metrics
  (`calimero_system_family_*`, `calimero_system_records`, `calimero_leader_index_*`; the
  [observability chapter](../src/content/docs/operate/observability.mdx)). Each step below says
  which series should move.

## What a node carries today

On three nodes, every group with three voters is on every node, so each node carries the whole
control plane:

| Part | Grows with | How it is held |
| --- | --- | --- |
| Root: accounts, passkeys, activity, packages, the node directory, a mirror of each organization | users and organizations | in memory (`SystemMachine` is `IN_MEMORY`), checkpointed as one row; a snapshot is the whole state |
| Tenant groups: one per organization | organizations: 20,000 Raft groups | each in memory, each with its own Raft core, timers, log and snapshots |
| Session groups: 4 | sessions | in memory |

The sharding note's projection, measured before the CBOR store and before root stopped keeping
session copies, was about 1 KB of serialized root state and about 5.7 KB of memory per person.
At 1M users that is about 1 GB per root snapshot and several GB of memory per copy, before the
tenant and session groups.

Adding nodes does not reduce any of it. Placement spreads the votes and the leaders, but every
system member is still a learner of every group, and root is on every node.

## The plan

Two problems, in this order:
- **Make three nodes carry 1M users and 20k organizations** (steps 1 and 2).
- **Make each added node take a share** (steps 3 to 5).

### 1. Organization buckets

Organizations are hashed into a fixed number of tenant **buckets**, each one Raft group,
instead of one group per organization.

- **Count.** Fixed when the cluster is created: `--tenant-buckets` at genesis, recorded in root,
  default 256, never changed afterwards. Enough to spread over a few dozen nodes, few enough that
  three nodes hold every group without strain. 256 groups at 20k organizations is about 80
  organizations per bucket.
- **Which bucket.** `bucket = hash(org id) mod buckets`, computed by every node with no lookup.
  Root's `tenant_groups` becomes the bucket table: bucket to group id, formed once each.
- **What changes in the tenant machine.** Every place that assumes one organization per group:
  - `ShardId::Tenant(org)` becomes `ShardId::Bucket(k)`.
  - A tenant machine holds several organizations; `own_org` becomes "the organizations hashed
    here".
  - `SeedTenant` seeds one organization into its bucket.
  - Each organization keeps its own block of app group ids, by its creation index, not its
    group's id.
  - Deleting an organization drops its records from the bucket, not the group
    (`prune_deleted_tenants`).
  - Root's mirror, `sync_tenant` and `tenant_sync` work per organization, as now, within the
    bucket.
  - Read-index rounds become per bucket (`IndexOf::Tenant { org }` becomes
    `IndexOf::Bucket { k }`). Fewer groups means more requests share each round.
- **Metrics that should move:** `calimero_system_family_groups{family="tenant"}` drops from one
  per organization to `buckets`, with the Raft core count and timers that go with it.

### 2. State on disk, and snapshots of what changed

The system machines move from in memory to disk, as app groups are:

- **Root and buckets become disk machines.** Their state lives in RocksDB rows (`StateTx`), read
  per key, not one in-memory `SystemState` with a whole-state checkpoint. This is the largest
  change: `SystemState`'s maps become keyed rows, and `apply` reads and writes through the
  transaction. It can be done one area at a time: accounts and sessions first, the largest by
  count.
- **Delta snapshots**
  ([calimero-network/core#5518](https://github.com/calimero-network/core/issues/5518)). A
  snapshot carries what changed since the last one the follower holds, so catching up costs what
  changed, not the whole state.
- **Metrics that should move:** process memory stops growing with `calimero_system_records`;
  `calimero_system_state_bytes` stays bounded per snapshot.

Steps 1 and 2 together are what the first three-node deployments need at the target.

### 3. Rebalance groups as nodes join

A cluster that started on three nodes founded every bucket and session group there.
[Placement](system-group-placement.md) places only new groups, so a fourth node would vote in
none of them. On every reconcile, each group's leader:

- computes the voters `placement::family_voters` would pick now;
- moves at most one voter toward them (a learner first, then the voter change), only while the
  group has all three voters and no other move of it runs.

The moves are gradual: at most one voter per group per reconcile, and at most a bounded number
of groups per node per reconcile. With buckets that is a few hundred moves when a node joins,
not 20,000.

Leadership follows by **leader transfer**. Since openraft 0.10
([calimero-network/core#5691](https://github.com/calimero-network/core/pull/5691) moved `calimero-log` onto it) a group can hand its leadership to a
caught-up voter; `calimero_log::Group::transfer_leader` is the stub that waits only for the
transport to carry openraft's transfer RPC. With it, a group whose leader sits on an overloaded
node hands it to its least-loaded voter, after a move or a failover. That also answers the
leadership question placement left open.

- **Metrics that should move:** `calimero_system_family_groups{role="voter"}` and
  `{role="leader"}` even out across nodes after a join.

### 4. Groups held only by their voters

[calimero-network/core#5675](https://github.com/calimero-network/core/issues/5675). A bucket
lives on its three voters only, log and state: other nodes stop being its learners.

- **Requests that land on another node** are forwarded to the bucket's voters: organization
  routes, the organization's apps' access checks. The checks go through the batched read-index
  path (`internal/read-index`), plus a short-lived cache of the answer on the asking node,
  bounded by the read-index lease rule ([reads](../src/content/docs/protocol/reads.mdx)).
- **Raft admission** for a bucket becomes its members only, as an app group's is.
- **Metrics that should move:** `calimero_system_family_groups{role="learner"}` drops to zero;
  each node's `calimero_system_family_state_bytes{family="tenant"}` becomes about 3/N of the
  total.

### 5. Accounts and sessions in buckets

- **Accounts** (accounts, passkeys, activity) move out of root into **account buckets**, hashed by
  account id, placed and held as tenant buckets are. Root keeps the fleet, packages and the node
  directory, which do not grow with users. Sign-up, sign-in, recovery and the checks that span
  organizations read the account's bucket through the same forwarded path.
- **Session records** (refresh tokens) live in session buckets held only by their voters. The
  **revocation list** stays on every node: it is small, and every request checks it. Session
  tokens are signed by the node that issued them, so a request still verifies on the node it lands
  on with no network hop; only a refresh and a revocation travel.
- **Metrics that should move:** root's `calimero_system_state_bytes` stops growing with
  `calimero_system_records{kind="accounts"}`.

## Order

| Step | Pays off | Depends on |
| --- | --- | --- |
| 1. Organization buckets | at three nodes | placement |
| 2. State on disk, delta snapshots | at three nodes | — (accounts and sessions first) |
| 3. Rebalance as nodes join | from the fourth node | placement |
| 4. Groups held only by their voters | from the fourth node | 1, 3 |
| 5. Accounts and sessions in buckets | from the fourth node | 2, 4 |

Each step is its own pull request, behind its own cluster-version feature, with a deep upgrade
case and the metrics above checked in staging before the next.

## Open questions

- **Node size.** The RAM and disk of a node decide whether step 2 is needed before 1M users or
  only well after, and the default bucket count.
- **Bucket count.** 256 fits clusters up to a few dozen nodes. A cluster expected to grow past
  that should be created with more; the count cannot change later without moving organizations
  between buckets.
- **Leader transfer.** Step 3 adds the transport's transfer RPC so leadership can be handed on;
  until then it piles up where elections put it, and the leader series will show by how much.
