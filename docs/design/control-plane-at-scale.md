# Design: an elastic control plane, from three nodes to a hundred

Status: **proposed**. It follows [system-group placement](system-group-placement.md) (groups on
three voters placed across the fleet, and draining a node before it is removed) and the
[sharding note](system-group-sharding.md) (root, a tenant group per organization, session
groups).
The code it changes is laid out as [the control plane's code](control-plane-code.md) proposes.

## Goal

- **Scale:** 1M users and 20k organizations per cluster, and beyond.
- **Elastic:** a cluster starts on three nodes and grows to a hundred, or shrinks. Each added node
  takes a share of the control plane's data and load, and each removed node hands its share on,
  with no operator step beyond adding or removing the node.
- **Nothing sized in advance:** no shard or bucket count fixed when the cluster is created. The
  number of groups follows the data; their placement follows the nodes. Every threshold is a
  cluster setting the operator can change at runtime.
- **Every cluster starts fresh** on the release that brings each step, behind its
  cluster-version feature: no migration of an earlier layout.
- **No test environment:** capacity is measured once deployed, with the control plane's metrics
  (`calimero_system_family_*`, `calimero_system_records`, `calimero_leader_index_*`,
  [observability](../src/content/docs/operate/observability.mdx)). Each step names the series that
  should move.

## Where things stand

| Part | Grows with | Today |
| --- | --- | --- |
| Root: accounts, passkeys, activity, packages, the node directory, a mirror of each organization | users, organizations | one group on every node, in memory, a snapshot is the whole state |
| Tenant groups: one per organization | organizations | 20,000 Raft groups at the target; every node holds every one (voter or learner) |
| Session groups: `SESSION_SHARDS` = 4 | sessions | a fixed count; every node holds every one |

Placement spreads the votes and leaders of new groups, but every node still holds and applies the
whole control plane, root stays on every node, and existing groups never move to a node that
joins later. The sharding note's projection was about 5.7 KB of memory per person (before the CBOR
store): several GB per node at 1M users, on every node.

## The model: ranges that split, merge and move

### Families and ranges

Each kind of control-plane record is a **family**, keyed by a 64-bit hash of its owner id:

| Family | Key | Holds |
| --- | --- | --- |
| `orgs` | hash(org id) | an organization's record, members, teams, invites, its apps' records |
| `accounts` | hash(account id) | accounts, passkeys, activity, recovery |
| `sessions` | hash(session id) | refresh records |

The hash is the first 8 bytes, big-endian, of `SHA-256("calimero.range.v1\0" || family || "\0" ||
owner)` (`shard::owner_hash` in `calimero-control-plane`): the family's name is in the domain, so
one id hashes differently in each family, and the version is too, so a later hash is a new domain.
The rows are keyed by it from 1.0 on (rows that ride the 1.0 cutover, so no migration): an
account's record and activity, an organization's record and its members' rows, a revoked session,
and each index that finds records by owner (a passkey's account, a token's account or session)
lead their keys with it. A row read by an id that is not its owner's (a passkey's credential id,
a refresh token's hash) is led by that id's hash, since a read knows only that id. The maps the
state still holds whole (API keys, recovery codes, invites) are keyed by id until they move to
tables.

A family's hash space is cut into **ranges** `[lo, hi)`. Each range is one Raft group with three
voters (a setting), placed by [placement](system-group-placement.md). A new cluster starts with
one range per family. Hashing owners, not ordering them by name, spreads them evenly over a range
and means a split point is a number, not a key to search for.

**Root** keeps what is small and cluster-wide: the fleet, packages and releases, governance, the
cluster version, and the **range directory**, the table of every family's ranges: `lo`, `hi`, the
group id and a generation that rises with each change. It is a few thousand rows at most, read by
every node to route a request: `family + hash(owner) → range → group`. Root's records do not grow
with users or organizations.

### Splitting a range

A range's leader splits it when the range passes a threshold:

- its state is larger than `rangeSplitBytes` (default 64 MiB), or
- it applies more than `rangeSplitWrites` entries a second (default 500), sustained over a few
  minutes.

A split copies nothing:

1. The leader logs `SplitRange { at }` in the range's own log, `at` being the hash that halves its
   rows (or its writes, for a hot range).
2. At that log position every voter of the range holds the same state (Raft). Each voter founds
   the new group for `[at, hi)` locally, with the same voters, seeded from its own copy of those
   rows at that position: deterministic, so every copy is identical, with no snapshot sent.
3. The range stops taking writes for `[at, hi)` from that position on: such a request is answered
   **`421 MOVED`** naming the new group, and the node that forwarded it retries there.
4. The leader writes `RangeSplit { family, range, at, group }` to root: the directory now routes
   `[at, hi)` to the new group, with a new generation.
5. The old range drops the rows of `[at, hi)`.

A split interrupted between steps (a leader failure) is finished by the next leader: the new
group, the fence and the directory entry are each idempotent and checked on every reconcile.

The new group starts on the old range's voters and is then spread by rebalancing, below. So a
split is cheap and local, and moving data happens one voter at a time afterwards.

### Merging ranges

Two adjacent ranges whose combined state is under `rangeMergeBytes` (default 16 MiB) and whose
combined writes are low are merged: the left range's leader first moves its voters onto the right
range's voters (rebalancing), then logs `MergeRange`. Both groups then hold the same rows at the
same log positions on the same nodes, the left group takes the right group's rows, the directory
drops the right range, and the right group is removed. Merges keep the group count low after
shrinking or deleting.

### Rebalancing

Each node's reconcile, on the groups it leads, moves load toward an even spread:

- **Votes.** For each group, compare its voters with the nodes `placement::family_voters` would
  pick now (zones first, then load). If one voter sits on a node whose load is above the cluster's
  mean by more than `rebalanceSlack` (default 10%), move it: add the better node as a learner,
  catch it up, swap the vote.
- **Leaders.** If this node leads more groups than its share, hand one to a less-loaded voter
  (**leader transfer**). openraft 0.10 supports it since
  [calimero-network/core#5691](https://github.com/calimero-network/core/pull/5691);
  `calimero_log::Group::transfer_leader` is a stub waiting only for the transport to carry
  openraft's transfer RPC.
- **Pace.** At most `rebalanceMovesPerReconcile` moves per node per reconcile (default 2), so
  adding a node spreads load over minutes without a storm.
- **Load** is a node's groups voted in, bytes held and entries applied a second, weighted. Each
  node reports its own (the same numbers its metrics show) in a small heartbeat to root's
  directory, so every leader sees the same picture.

Adding a node: it registers, joins root as a learner, and ranges move onto it until it carries its
share. Removing a node: the drain from [placement](system-group-placement.md) moves every vote off
it first.

### Holding a range only on its voters

A range's log and state live on its voters only. Other nodes are not its learners
([calimero-network/core#5675](https://github.com/calimero-network/core/issues/5675)). A request
for an owner whose range this node does not hold:

- **Writes** are forwarded to the range's leader, as app calls are.
- **Reads and access checks** ask the range's leader for a read index and the answer in one
  request (the batched `internal/read-index` path, extended to carry the read), with a short cache
  on the asking node, bounded as the read-index lease is ([reads](../src/content/docs/protocol/reads.mdx)).
- **Session checks stay local**: session tokens are signed by the node that issued them, and the
  **revocation list** (sessions ended before they expire) is a small table every node holds. Only
  a refresh and a revocation travel.
- **Raft admission** for a range is its members only, as an app group's is.

So a node holds about 3/N of each family, and its memory, disk and apply load fall as nodes join.

### State on disk

Ranges and root are disk machines, as app groups are: rows in RocksDB through `StateTx`, read per
key, not one in-memory `SystemState` serialized whole. Snapshots carry what changed since the
follower's last one ([calimero-network/core#5518](https://github.com/calimero-network/core/issues/5518)).
A range's size is then bounded by the split threshold, not by memory, and catching up costs what
changed.

## What changes in the code

- **`ShardId`**: `Tenant(org)` and `Session(k)` become `Range { family, lo }`; routing
  (`shard_for`, `SystemCmd::scope`) looks the owner's hash up in the directory.
- **`SystemState`** splits by family into keyed rows. A range machine holds the rows of its
  `[lo, hi)`. Root keeps the fleet, packages, governance and the directory.
- **Organization and account records** move out of root into their families. The checks that span
  them (an account's organizations, an organization's members' accounts) read the owner's range
  through the forwarded path, or carry the record they need in the command, as tenant commands
  carry a member's `standing` today.
- **App group ids** come from the directory's allocator in blocks per organization, independent
  of which range holds the organization.
- **Feature gates**: `RangeDirectory` (directory, routing, `421 MOVED`), `RangeSplit`,
  `RangeMerge`, `Rebalance` and `RangeOnlyOnVoters`, each with its release; a cluster created on
  that release starts on ranges.

## Steps

| Step | What a deployment gets | Metrics that should move |
| --- | --- | --- |
| 1. Range directory, `orgs` family on ranges, splits | organizations in few groups at three nodes, more as they grow | `calimero_system_family_groups{family="tenant"}` follows data, not organization count |
| 2. State on disk, delta snapshots | memory stops growing with records | process memory flat while `calimero_system_records` grows |
| 3. Rebalancing and leader transfer | each added node takes a share | `calimero_system_family_groups{role="voter"\|"leader"}` even out after a join |
| 4. Ranges held only by their voters | each node holds about 3/N | `role="learner"` goes to zero; `calimero_system_family_state_bytes` per node falls as nodes join |
| 5. `accounts` and `sessions` families on ranges, merges | root stops growing with users | root's `calimero_system_state_bytes` flat as accounts grow |

Each step is its own pull request with its feature gate, a deep upgrade case, cluster tests on
three, five and seven nodes (in process), and the metrics above checked in staging before the
next.

## Settings

All in root, set by the operator (`POST /ops/quotas`-style, signed), with these defaults:

| Setting | Default | What it does |
| --- | --- | --- |
| `rangeReplicas` | 3 | voters per range |
| `rangeSplitBytes` | 64 MiB | split a range past this state size |
| `rangeSplitWrites` | 500 / s | split a range past this sustained write rate |
| `rangeMergeBytes` | 16 MiB | merge two neighbors under this combined size |
| `rebalanceSlack` | 10% | how far above the mean load a node may be before votes move off it |
| `rebalanceMovesPerReconcile` | 2 | moves per node per reconcile |

## Open questions

- **Root's own scale.** Root keeps the fleet, packages and the directory, all small, but every
  node still holds and applies it, and every system write that touches the directory goes through
  its leader. Splits and moves are rare (minutes apart), so that should hold to a hundred nodes;
  the root series will show.
- **Cross-family commands.** A few commands touch an organization and an account at once (joining
  an organization, removing a member). They become a write on one range carrying what it needs
  from the other, judged again at apply, as tenant commands carry a standing today. Which commands
  need this is the first thing step 1 lists.
- **The order of 1 and 2.** Both are needed before 1M users on three nodes. Step 1 is smaller and
  first; if staging shows memory as the first limit, step 2 moves ahead of it.
