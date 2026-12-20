# Release end of life: no cluster stuck on an old release

Status: proposed. Covers core and mdma.

## The problem

A new node release reaches a cluster as new nodes that join it. Each app moves onto them once
its approver approves the release, and the old nodes leave once no app is left on them
([mdma's rollout driver](https://github.com/calimero-network/mdma/blob/master/dispatcher/app/rollouts.py)).
Who approves is fixed when the cluster is created (`governance.releases`):

- `operator`: Calimero approves for every app, and the rollout finishes by itself;
- `owner`: each app's publisher approves with a passkey, and **mdma never moves an app whose
  approver has not approved**. Data never moves to an image its approver didn't approve
  ([Governance](https://calimero-network.github.io/core/protocol/governance/)).

On an `owner` cluster, one publisher who never approves keeps their apps on the old nodes, so
the old nodes never leave. That has three costs:

1. **The cluster version never rises.** Every feature gate reads one cluster-wide version
   ([The cluster version](https://calimero-network.github.io/core/protocol/upgrades/#the-cluster-version)),
   so no gated feature (a storage saving, a new command) turns on for anyone on the cluster.
2. **Old images live on.** Fixes in the new image (a wasmtime advisory, say) don't reach the
   old nodes, and they serve every app still placed on them.
3. **Every later release waits too**, since releases roll one after another.

With thousands of publishers on one cluster, at least one never approving is close to certain.
So under `owner` governance a shared cluster stays on its first release forever.

## What already exists

- **Shared clusters are `operator` by default.** As of the mdma change this note goes with,
  mdma refuses `owner` for a shared cluster
  ([`governance.SHARED_IS_OPERATOR`](https://github.com/calimero-network/mdma/blob/master/shared/mdma_common/governance.py)).
  A flag day that recreates a shared cluster made with `owner` brings it back as `operator`.
  A publisher who wants to approve its own images uses a dedicated cluster.
- **Release deadlines.** The operator can set a deadline per release. After it, an approver who
  hasn't approved loses new work (creating, installing and upgrading apps, `409 RELEASE_DEADLINE`),
  and no new app is placed on a node past a deadline. Running apps keep running and no data moves
  ([Release deadlines](https://calimero-network.github.io/core/protocol/governance/#release-deadlines)).
  A deadline pushes approvers, but it can't make the old nodes leave.

So what's left is `owner` clusters, which are dedicated by default. There only the owner's own
apps hold the cluster back, but the old images and the stuck cluster version are still ours to
run and support.

## Proposal

### 1. A published support window

Each node release has a published support window, counted from the day the operator approves it
in mdma:

| Day | What happens | Status |
|---|---|---|
| 0 | Release approved; rollouts scheduled. Every app whose approver has approved moves | exists |
| 0 onward | App-scoped features turn on for each app as it moves (section 3) | new, core |
| 30 | **Release deadline** on the previous release: stragglers lose new work; mdma and the console notify them | exists (core), notices new (mdma) |
| 90 | **End of life** of the previous release: unapproved apps are parked (section 2), old nodes leave, the cluster version rises | new, core and mdma |

We support the current release and the one before it. Day 90 is a default; a contract can buy a
longer window (extended support, priced).

### 2. End of life: park, don't move

At end of life, an app whose approver still hasn't approved is **parked**:

- it stops serving: calls, views and watches answer `410 APP_PARKED`, naming the release to
  approve;
- its state is sealed so that **only an image its approver has approved can open it**. Then the
  old nodes leave the cluster and the cluster version rises for everyone else;
- once the approver approves the new release (or a newer one), the app is restored onto
  approved nodes and serves again, from the point where it was parked.

The hard requirement is the sealing. Backups today are sealed under the cluster key K_c, which
every node of the cluster holds, the new image included
([Encryption](https://calimero-network.github.io/core/protocol/encryption/)). Parking under K_c
would let the unapproved image open the data, which governance forbids. Today the rule is
enforced by the nodes that hold the data (`Node::may_send`), and those nodes are leaving. So a
parked app needs a key that is released only to an image in its approved set:

- **Option A: a parking key from mero-kms, bound to the app's approved set.** Before leaving,
  the last old replica writes the app's snapshot sealed under a fresh key. That key is wrapped
  by mero-kms under a release policy naming the measurements the approver approved. The sealed
  file sits in the blob store (opaque to every node). A node restores it only after mero-kms
  releases the key to its attested image, which happens once the approver approves that
  release. Cost: a per-app release policy in mero-kms, fed by the approvals in the system state,
  signed by the approver's passkey. This is the right end state. It is the largest change, and
  it needs a security review.
- **Option B: export to the owner, then delete.** Before end of life, the owner exports the app
  (`POST /apps/{app}/export`, which runs on the old image and needs the owner's passkey).
  Afterwards the app is removed. Cheap, but data is lost for anyone who ignored the notices.
  Acceptable only as a fallback for apps nobody answers for.
- **Option C: keep one old node per parked app's replica set.** Rejected: any old node keeps
  the cluster version where it is, which is the problem.

Recommendation: build option A, and offer B as the owner's choice during the window. Until A
exists, a dedicated `owner` cluster past end of life is **unsupported**: it keeps running, but
gets no fixes and no new features, and its contract says so.

### 3. App-scoped features turn on per app

Many gated features change only an app group's own entries or rows. One example is
`RingReplayEvents` (core PR 6160): a key-less call's idempotency record points at the event ring
instead of copying the events. Such a feature only needs every replica **of that app** to apply
the new shape alike, not the whole cluster. So:

- `Feature` gains a scope: `Cluster` (system commands; read from the logged cluster version, as
  today) or `App`;
- the app's leader logs `SetAppFloor { version }` in the app's own log, once every member of the
  group reports that version or newer (the check the system leader makes for the cluster
  version, done for one group). The floor only moves forward;
- the app's leader refuses to add a member below the floor, and placement skips such nodes for
  that app. This rule is what makes per-app activation safe: an older replica added later would
  apply marked entries the old way, and the replicas' state digests would split;
- the leader marks an entry with an app-scoped feature when the cluster version **or** the
  app's floor brings it. Apply still reads only the entry, so a log replays the same everywhere;
- `SetAppFloor` is itself a new command, so it needs one cluster-wide gate once. Features gated
  after the release that ships it turn on per app.

Apps whose approvers approve get the new behaviour on day 0, without waiting for day 90.

### 4. mdma

- **Notices.** Day 0, 14, 30 (deadline), 60 and 83: to each approver waited on, from the
  existing `OrgPendingRelease` rows, by email and in the console.
- **End-of-life step** in the rollout: on day 90, park each unapproved app (core's park route,
  operator-signed), then go on to `remove_old`. The rollout's state records parked apps; the
  console shows them, and approving restores them.
- **A stuck-rollout alert**: a rollout still `rolling` past its deadline, with the approvers it
  waits on.

## Tests and compatibility

- Parking is a new app-group command and a new stored shape (the parked file and its
  manifest): a `Feature`, a format version for the parked file, and an upgrade case (an app
  parked on one release, restored on the next).
- `SetAppFloor`: a cluster test where one app's replicas are all on the new release and another
  app has one on an old node. The first app's entries are marked, the second's aren't, and
  replica repair refuses to put the first app on an old node.
- mdma: an end-of-life rollout parks the unapproved apps, removes the old nodes and completes.
  Approving afterwards restores the app.

## Open questions

1. Mero-kms per-app release policies (option A): how approvals in the system state reach
   mero-kms, signed so that neither the operator nor a node can forge one.
2. The length of the window: 90 days, or a number tied to the release cadence.
3. Whether a parked app's storage is billed while parked (it still takes space), and for how
   long it's kept before deletion if nobody approves.
