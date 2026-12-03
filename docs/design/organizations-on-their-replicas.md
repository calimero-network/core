# Design: an organization's group held only where it is used

Status: proposal. Step 3 of [system state at scale](system-state-at-scale.md); the long-range
model is "Holding a range only on its voters" in [control plane at scale](control-plane-at-scale.md).

## The problem

Every node holds every organization's tenant group. Placement
([system-group placement](system-group-placement.md), `placement::family_voters`) puts each
tenant group on three voters, but `Node::add_system_learners` then adds every other system
member as a learner, so each node:

- runs a Raft core for every organization: about **76 KB per group** whether it is quiet or not
  ([quiet groups](quiet-groups.md)), so about **1.5 GB at 20,000 organizations** on every node,
  at 3 nodes or at 100;
- applies every organization's writes, and stores each tenant's state, including each tenant's
  replica of root's registries (packages, bundles, the fleet, deployments, members' accounts:
  `tenant_sync::RootRecord`), so the registries are held once per organization on every node.

Adding nodes spreads voting and leadership, but not memory, disk or apply work. At 100 nodes
every node still does the work of all 20,000 organizations.

The learners exist for reads: `Node::sys_org`, `Node::org_of`, `Node::org_fresh` and the
`standing` of accounts all read the tenant locally, and `org_fresh` waits until this node hosts
the tenant (`await_tenant_ready`). Root keeps a mirror of each organization (`MirrorTenant`), but
authority is never judged on it: it can lag the tenant (the mirror is written after the tenant
applies, with the reconcile loop as a backstop).

## Who reads an organization, and why

| Reader | Where it runs | What it reads |
|---|---|---|
| Access checks on org routes (`api/orgs.rs`, `api/approvals.rs`, `consent_page/orgs.rs`) | the node the client reached | the org record: a role, `may_grant`, `standing_of` |
| App access (`may_reach` in `api.rs`, `api/calls.rs`, `node/component.rs`) | the node the client reached, then the app's leader | the org record of the app's organization |
| Host functions on a caller's standing (`component.rs`, `with_org`) | the app's replicas, during a run | the org record |
| Xcall delegation (`node/component.rs`) | the calling app's leader | the target app's org record |
| Invites, sign-up with an invite (`api/auth.rs`, `consent_page.rs`) | the node the client reached | the tenant's `invites` |
| Org writes (`sys_write` routed to the tenant) | forwarded to the tenant leader (`internal/system`) | the tenant's state, at apply |

Two groups of readers stand out:

- **App replicas read their organization on every run.** A node that hosts an app needs its
  organization's record at hand, as it needs the app's own state.
- **The node a client reached reads it once per request,** for the access check, before it
  forwards or answers.

## Design

### 1. Who holds a tenant group

A node holds organization X's tenant group when:

- it is one of the group's **three placed voters** (as now); or
- it **hosts a replica of one of X's apps**, as a learner; or
- the group is **moving** to it (a learner while it catches up, as now).

No other node holds it. `add_system_learners` becomes `tend_tenant_learners`: the tenant's
leader adds the replica nodes of the organization's apps (from root's mirror, which names each
app's replicas) and removes learners that no longer host one. A node that leaves a group drops
its data (`Engine::remove_group`).

So a node holds the tenants it votes in plus those whose apps it runs: about `3/N` of the
organizations, plus the ones its apps belong to. App runs keep reading the organization locally,
with no new round trip on the hot path.

### 2. Root records where each tenant lives

Root keeps `tenant_groups: org → group` and, while a group is being founded, its founding
voters (`founding`, `FoundGroup`). It gains `group_voters: group → voters` (a `TrackedMap`, one
row per group), written by a tenant or session group's leader when its voters change
(`NoteGroupVoters`, like an app's replica move), so a node that holds no copy knows where to ask. A node keeps the leader it last heard from each group and
follows `NotLeader` redirects.

### 3. Reads from a node that holds no copy: ask a member, one round trip

A new peer route, `internal/org-read`, answers a small typed question about one organization
together with the read index it answered at:

```text
OrgQuery::Role { account }               -> Option<OrgRole>
OrgQuery::Standing { accounts }          -> standing_of(accounts)
OrgQuery::MayGrant { account, bits }     -> bool
OrgQuery::Invite { key }                 -> Option<Invite>
OrgQuery::Record                         -> Option<Org>   (pages that list members, teams)
```

- The tenant's leader answers after it confirms leadership, in a round shared with the others
  asking (`led_read_index`), so the answer is as fresh as `org_fresh` is today.
- It rides the batched `internal/read-index` request when the asking node asks the same leader
  about other groups (`Node::leader_index`).
- The asking node caches answers for `Config::sys_read_lease`, keyed by organization and query:
  the same freshness today's lease gives a reused index. A write to the organization through
  this node drops its cache entries for that organization.
- `OrgQuery::Record` is the whole record, for pages that list members or teams; a page asks
  once per request. No constant caps an organization's members today, so a very large
  organization's record is a large answer (see open questions).

`Node::sys_org`, `org_of`, `standing` and `org_fresh` keep their signatures where they can.
The 15 callers that pass a closure over the whole `SystemState` (`sys_org(org, |s| ...)`) and
the callers of `org_of` that only need a role or a standing move to these queries; each reads
one of the shapes above.

**Why not forward the whole request** to a member, as app calls are forwarded? The request's
other reads (root, the caller's session) are on the node the client reached, an org page mixes
several organizations, and a forwarded request carries the caller's judged identity to another
node. A typed query keeps every judgment where it is made today and moves only the facts.
Forwarding stays as the path for org **writes** (as now).

### 4. Clients go where their organization is

mdma sends a client to a node that holds its organization where it can (one of the tenant's
voters, or a node that hosts the app it uses), so most requests read locally and the query path
is the fallback. Each node exposes the tenants it holds in `/ops/groups` (already per group).

### 5. Turned on by the cluster version

`Feature::TenantsOnReplicas`. Below it, every node holds every tenant (as now), so a node of the
release before never meets a tenant it does not hold. From the version on, tenant leaders stop
adding other learners and remove them; nodes answer and use `internal/org-read`. Nothing new is
logged below the mark: `NoteGroupVoters` is refused `409 FEATURE_NOT_ACTIVE` until then.

## What does not change

- Authority: a tenant still judges its entries from its own log; a remote answer is the
  tenant's own applied state at a read index, never root's mirror.
- Root's mirror stays on every node, for routing, placement, Raft admission and quotas. Since
  [calimero-network/core#5781](https://github.com/calimero-network/core/pull/5781) it is
  tables: each organization a row (`orgs`), its members, capabilities and member metadata rows
  of their own (`orgMembers`, ...), so a membership change writes one row on root too. It still
  holds every membership on every node and grows with people, so narrowing it to what root
  reads (no member lists) is a later step.
- Session groups: four, held by every node (sessions are read on every request). Not in this step.

## What it buys

| At 20,000 organizations | Now | After (100 nodes) |
|---|---|---|
| Tenant Raft cores per node | 20,000 (~1.5 GB) | ~600 voted + those of hosted apps |
| Tenant writes applied per node | all | its tenants' |
| Copies of root's registries per node | one per organization | one per held tenant |

The cost: a request that reaches a node holding no copy of its organization pays one round trip
to the tenant's leader, cached for the read lease. With mdma routing clients to a holder, that
is the exception.

## Tests

- **Holding:** a 5-node cluster, organization X on voters {1,2,3}, its app on {3,4}: X is held on
  {1,2,3,4}, not on 5; moving the app to {4,5} adds 5 and drops nothing else; deleting the app
  drops 4's and 5's copies.
- **Access judged fresh from a non-holder:** a member removed through node 1; a request from that
  member to node 5 is refused at once (the regression
  `a_member_removed_from_the_org_does_not_reach_its_app_on_a_follower_behind`, run against a
  non-holder).
- **Leader moves:** the tenant's leader changes; node 5's next query follows the redirect.
- **Rollout:** a cluster below the version keeps every learner; raising it removes them, and
  every org route still answers on every node.
- **Upgrade case:** `group_voters` is a new kind of stored data: a case in
  `crates/node/tests/fault/upgrade_cases/` once the upgrade path runs again (it is skipped while
  `.github/upgrade-from` declares rc.41's cutover).
- **Measure:** `scale_load --urls` on separate machines, groups and memory per node before and after.

## Steps

1. `NoteGroupVoters` and `group_voters` on root (gated), written by each tenant and session
   group's leader.
2. `internal/org-read` with the queries, the answer cache, and the callers moved to the queries
   (behaviour-preserving: a node that holds the tenant answers locally).
3. `tend_tenant_learners` (voters plus app replica nodes) behind the version; drop a tenant's data
   when the node leaves it.
4. Tests above, docs ([replication](https://calimero-network.github.io/core/protocol/replication/),
   [reads](https://calimero-network.github.io/core/protocol/reads/)), mdma routing to a holder.

## Open questions

- **Organizations with apps everywhere.** An organization whose apps are on most nodes is held on
  most nodes. That is the right cost (those nodes run its apps), but placement could prefer
  putting an organization's apps on fewer nodes.
- **Invites looked up by key** (sign-up, `api/auth.rs`): root's `invite_org` maps the invite to
  its organization, so the node knows whom to ask. Confirm every invite path goes through it.
- **Very large organizations:** `OrgQuery::Record` returns the whole member list. A member cap,
  or paged member queries, before an organization reaches hundreds of thousands of members.
- **Root's mirror size** at 1M people: measure, then decide whether the mirror drops member lists.
