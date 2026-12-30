# Design: placing tenant and session groups beyond the system voters

Status: **built** (1.0.0-rc.41, behind `Feature::PlacedSystemGroups`), for
[calimero-network/core#5639](https://github.com/calimero-network/core/issues/5639). Read it
with the [sharding design note](system-group-sharding.md) (whose "Membership and placement"
section this fills in), the [system group chapter](../src/content/docs/protocol/system-group.mdx)
and the [replication chapter](../src/content/docs/protocol/replication.mdx).

## Where things stand

Since 1.0.0-rc.40 the control plane is a root group, one tenant group per organization and
`shard::SESSION_SHARDS` (4) session groups. Every one of them votes on the same three nodes:

- **Founding.** A tenant or session group is founded by `Node::initialize_on_system_voters`.
  The voters are root's first `FoundGroup { group, voters }` for that group, and the founder
  always fills `voters` with the system group's voters. The voter at `group % voters` founds
  it, so first leaderships spread over the three.
- **Afterwards.** On every reconcile, the group's leader runs `Node::follow_system_voters`,
  which sets the group's voters back to the system group's (`change_voters`).
  `Node::add_system_learners` adds every other system member as a learner.
- **Admission.** `api::internal::admit_raft` admits any system member's Raft messages for a
  tenant or session group: they all hold a replica, as voter or learner.
- **Removing a node.** `DELETE /ops/nodes/{id}` answers `503` while any group's voters differ
  from the system voters (`Node::system_family_lagging`). The groups follow a reconcile later,
  and removing nodes in turn before then could leave a group without a quorum.

So every organization's and every session's writes are voted on, fsynced and led by three
machines, whatever the fleet's size. On one machine the split cost more than it gained (the
sharding note's "At scale": organization writes 1,814/s single group, about 1,200/s sharded),
because a hundred groups on the same three voters add per-group cost without adding machines.

## Goal

A new tenant or session group gets its own voters, chosen across the fleet by zone and load,
as an app's replicas are. Its writes are voted on and led there. Root stays on the system
voters.

Not in scope:
- **Every node keeps holding every group as a learner.** That fan-out is
  [calimero-network/core#5675](https://github.com/calimero-network/core/issues/5675), a
  separate design. Keeping it means admission, access checks and reads stay as they are: any
  node can still read any organization from its own replica, and asks the group's leader for
  a read index (`Node::leader_index`).
- **App groups are unchanged.**
- **Groups that already exist are not moved** in the first step (see "Groups formed before").

## Design

### 1. Choose the voters when the group is founded

`initialize_on_system_voters` becomes `initialize_placed`. When it writes the `FoundGroup`, it
fills `voters` with `placement::family_voters`, a new function, instead of the system voters:

- **Candidates:** the registered replica nodes (`NodeRole::Replica`), not draining (section
  4), that are members of the system group. Every system member already hosts every group, so
  a chosen voter has the group's replica and its learner catch-up started already.
- **Count:** `membership::SYSTEM_VOTERS` (3), or every candidate when fewer.
- **Choice:** `placement::choose`, with each candidate's zone and its **family load**: the
  number of tenant and session groups it votes in. Any system member can count that from its
  own replicas' status, because it hosts every group.
- **Order:** rotated as `placement::order_for_leader` does, so the first voter (the founder
  and first leader) round-robins by group id.

The entry's shape doesn't change: `FoundGroup` already carries `voters`. What changes is which
nodes a founder writes there, and that the founder is the first of them instead of
`group % system voters`. A node that is not among them never initializes the group; it hosts
it as a learner, as today.

### 2. Keep the placed voters, replace only what must go

`follow_system_voters` is replaced on the group's leader by `tend_placed_voters`:

- **Keep** the group's voters as they are, so long as they are all registered, replica role
  and not draining.
- **Replace** a voter that was removed or is draining, with one `placement::family_voters`
  picks among the other candidates. The new voter joins as a learner first, is caught up, then
  `change_voters` swaps it in, as `follow_system_voters` already does.
- **Top up** a group with fewer than `SYSTEM_VOTERS` voters (founded on a small cluster) as
  nodes join, so a group founded on one node does not die with it.
- **Leave alone** a voter that is down but registered, as an app group does: a three-voter
  group keeps its quorum through one failure, and only a removal moves it.
- **Trim** a group founded on more than three voters (the session groups, founded with the
  cluster on its system voters) to three: this leader, then the least loaded.
- **Leave members alone** once this leader is no longer among the voters (it voted itself out and
  leads only until the group elects another): openraft takes a membership change only from a
  voting leader.

Every system member that does not vote in a group is its learner (`add_system_learners`). Below
the feature those are the system group's learners; with placement, a system voter a group was not
placed on is one too, or a write entering through it would find no leader.

A node places one group at a time (`Node::placing`) and counts, besides the groups it hosts, the
voters root recorded (`FoundGroup`) for groups whose voters it has not recorded yet: founders that
placed several groups in one reconcile otherwise all picked the same voters.

The group's own Raft membership is the record of its voters. Root keeps the `FoundGroup`
voters once the group is formed (`MarkGroupsFormed`), until the group's leader records its
voters (`NoteGroupVoters`, which drops them), so a node that places the next group still counts
this one: a node that holds no copy of a tenant group sees its voters only on root, and with
neither record in between a burst of new organizations all landed on the same lowest-id nodes.
Below `Feature::FoundingUntilVoters` (1.0.0) the mark drops them, as it did.

### 3. Turned on by the cluster version

A tenant group's leader on an older release would run `follow_system_voters` and put a placed
group back on the system voters. So placement waits for every node to support it:
- `Feature::PlacedSystemGroups` in `system::cluster_version::FEATURES`, with the release it
  ships in.
- Founders and leaders use sections 1 and 2 once the logged cluster version brings it
  (`SystemState::cluster_brings`), and the old founding and following below it, exactly as
  now.

The system leader raises the cluster version only once every node runs a release that has the
feature. From then on no node follows the system voters, so the two behaviors never fight over
a group.

### 4. Removing a node: drain first

Today removal waits for groups to follow the system voters. With placed voters it must wait
until no tenant or session group votes on the node:

- **`DELETE /ops/nodes/{id}`** first writes `DrainNode { id }`, a new node-written root
  command behind the same feature (`NodeRecord::draining`), when any group still votes on the
  node. It answers `503 UNAVAILABLE`, naming the groups, as the current `system_family_lagging`
  refusal does.
- **Each group's leader** sees the node draining on its next reconcile and replaces it
  (section 2). Placement never picks a draining node, for system-family groups or for app
  replicas.
- **A group the node still leads** counts too: a leader that voted itself out leads until the group
  elects another, and removed before then its messages would be refused while the group waits an
  election timeout for a leader.
- **`DrainNode` is refused**, as `RemoveNode` is, while an app keeps a replica on the node: a node is
  drained only on its way out. `POST /ops/nodes/{id}/drain` (added later) drains it with its apps on
  it, so they can move onto fewer than 3 nodes; the removal is refused as before until they did.
- **The same `DELETE`, sent again,** succeeds once no group votes on the node, as it does
  today once the groups have followed. `meroctl ops remove-node` already retries a `503`.
- **A drain is undone** by `POST /ops/nodes` registering the node again (clears `draining`).

A node never stops being a voter of a group that has not replaced it, so removing nodes one
after another keeps every group's quorum: the property `system_family_lagging` protects today.

### 5. What does not change

- **Admission** (`admit_raft`): a system member is still a member of every tenant and session
  group, as a voter or a learner.
- **Routing:** a write goes to the group's leader, and a read index is asked of it. Both find
  the leader from the local replica's status, as today. More groups led by more nodes is what
  `internal/read-index` batches.
- **Root, the 3 system voters, app placement, backups and restore.** Restore and refounding
  found each group again through `FoundGroup`, so they place it as a new group (to check in
  `restore::` tests, see below).

### Groups formed before

Groups formed before the feature turns on stay on the system voters. Section 2 keeps them
(their voters are valid), so they never move unless a system voter drains. Spreading them is a
later, separate step: a rebalance on each group's leader that moves at most one voter per
reconcile, towards the least-loaded zone, while the group's voters are all system voters. That
is churn on a live cluster, so it should come with its own measurement, after this one shows
what placement alone buys.

## What it buys, and what it does not

- **It buys** voting, fsyncs and leadership spread across every replica node: an organization's
  writes cost its three voters, not the three system voters. That is the step the sharding
  note says sharding needs to pay off.
- **It does not** reduce what every node receives: each still holds every group as a learner
  ([calimero-network/core#5675](https://github.com/calimero-network/core/issues/5675)). At
  10 nodes that is acceptable. At hundreds it is the next limit.
- **Whether it pays at all** depends on the control plane being a limit, which only the
  multi-node baseline (`scale_load --urls`) can show. On one machine every node shares the
  same cores, so the in-process bench can show correctness and per-group cost, not capacity.

## Tests

Each item names the break it catches.

- `placement::tests`: `family_voters` covers zones before load, counts family load, never
  picks a job node or a draining one, and returns every candidate when fewer than three. Catches
  a regression to "always the system voters" and a draining node being picked.
- **Cluster, 5 nodes** (`tests/it/tenant_placement.rs`):
  - **A new organization's group gets its own voters.** It votes on 3 of 5 nodes, and across
    organizations every node votes in some group. Catches founders still using the system
    voters.
  - **A write on a node that votes in no tenant group** commits and is read back fresh through
    every node. Catches routing or freshness that still assumes a system voter leads.
  - **One voter stopped:** the group keeps its quorum and serves writes.
  - **A node removed while it votes in groups** answers `503` naming them, they move off it, and
    the same removal then succeeds. No group loses its quorum. Catches the removal guard.
  - **A group survives the restart of every node.**
- **Below the feature:** a cluster on a cluster version without `PlacedSystemGroups` founds on
  the system voters and follows them. Catches a gate that leaks.
- **Upgrade path:** a `DeepCase` in `crates/node/tests/fault/upgrade_cases/30_organizations.py`
  (`since` = the release). Organizations made on the old release keep working after the roll;
  one made after it is placed.

## Steps

1. **This note, approved.**
2. **One PR:** sections 1 to 4 for tenant groups, with the tests above. It is a new feature
   behind the cluster version, so the title is `feat(node): ...`.
3. **Session groups,** the same way. There are only four, so this is small; it can go in step 2
   if review prefers.
4. **After a multi-node baseline:** measure organization writes/s on 3, 5 and 10 machines
   before and after, then decide on the rebalance of older groups and on
   [calimero-network/core#5675](https://github.com/calimero-network/core/issues/5675).

## Decisions

- **Three voters per group**, like apps and root.
- **Draining is part of `DELETE /ops/nodes/{id}`** (`DrainNode`, carrying the same operator
  signature as `RemoveNode`), not a separate route.
- **Session groups are placed in the same change** as tenant groups.

## Open questions

- **Leadership.** Placement spreads first leaderships only. After failovers, leadership piles
  up where it lands (openraft 0.9 has no leader transfer). Is the cluster manager's rebalance
  through moves enough here, as it is for apps?
