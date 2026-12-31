# Design: system-group tenant sharding (O5)

Status: **shipped, 1.0.0-rc.40, a hard cutover.** The single-group path and the
`shard::ACTIVE` switch are gone: every cluster runs the root group, a tenant group
per organization and the session groups. A cluster on an earlier release is
recreated, not rolled (`.github/upgrade-from`, mdma's `CUTOVERS`,
[Compatibility](../src/content/docs/operate/compatibility.mdx)). The sections below
keep the design and the bring-up record as it was written, so they still speak of
the switch; "At scale" records what the cutover buys and costs. A node of this
release refuses an earlier release's data directory (store format 3,
`calimero_log::STORE_FORMAT`), and a cluster founded again from backups refuses a
system backup holding an organization no tenant group holds
(`node::restore::refuse_unsharded`). Since "At scale" was measured, root keeps no
copy of a session it hands to its session group, and a sign-up writes root once.
Open: a multi-node validation on separate machines, and placing tenant and
session groups on nodes other than the system voters.

This is the O5 item of the performance design. Read it with the system-group
chapter (`docs/src/content/docs/protocol/system-group.mdx`) and the upgrades
chapter (`docs/src/content/docs/protocol/upgrades.mdx`); the terms here are
theirs.

## The problem

The control plane is a single Raft group of exactly three voters
(`SYSTEM_GROUP` = group 1, `membership::SYSTEM_VOTERS`), an `IN_MEMORY` machine
checkpointed through snapshots. It holds every area of control-plane state (11
`Area`s, `SystemCmd::area`) and, until the read-index lease (O2), is also on the
data-plane hot path: every credentialed or gated request reads it through a
read-index round (`Node::sys_fresh`).

Two pressures converge on that one group at fleet scale (hundreds to thousands
of nodes):

1. **Access reads** — one read-index round per credentialed request. O2
   (`Config::sys_read_lease`) takes these off the group with a bounded-freshness
   lease, which is the first and cheapest step of this ladder and is already
   landed separately.
2. **Control-plane writes** — sign-ups, sessions and refreshes, app and
   organization creation, approvals. These are real log appends on one leader,
   and one three-voter group's append rate is the ceiling. No lease helps a
   write; the only way past it is to **shard the writes**.

This note is about (2).

## Why shard by tenant, not by area

The state is already a clean partition into 11 areas (`SystemCmd::area`), so
splitting the log along area boundaries (one group per area, or a few groups of
grouped areas) looks natural. It is the wrong seam.

A single `CreateApp` is not confined to the `Apps` area. It reads:

- the **fleet** quota (`state.quotas.max_apps_per_account`, `Area::Fleet`),
- the caller's **organization** membership (`Area::Orgs`), and
- the **release** it instantiates (`Area::Packages`).

Cutting between areas shears this one command across three groups, turning a
single-group write into a distributed transaction. Many control-plane writes are
coupled this way: the hot, coupled core is *a tenant's* apps, members and
sessions reading *that tenant's* quotas and memberships.

Sharding by **tenant** (organization) keeps the coupled core whole inside one
shard and cuts only where the data is genuinely independent — one organization's
control plane from another's. The cross-shard reads that remain are to
**cluster-wide** state (the fleet quota, the package release), which changes
rarely and can be read across shards or cached, not written transactionally.

So the split is: a **root** group for cluster-wide state, and one **tenant
shard** per organization for that organization's own state. Leaders then spread
across nodes per tenant instead of funnelling through one.

## Placement of the 11 areas

`crates/control-plane/src/system/shard.rs` encodes this as `area_placement(Area) ->
Placement` (`Root`, `Tenant`, or `Scoped`), with `shard_for(area, scope)`
resolving a specific command to a `ShardId`:

| Area | Placement | Why |
| --- | --- | --- |
| `Fleet` | Root | Nodes, quotas, pools, genesis, the cluster version — cluster-wide. |
| `Packages` | Root | Bundles, releases, publishers — shared by every tenant. |
| `Compute` | Root | The compute queue and byte charges — a cluster resource. |
| `SignUp` | Root | The sign-up policy and invites — a cluster policy. |
| `Apps` | Tenant | An app instance belongs to one organization. |
| `Orgs` | Tenant | An organization's members, teams and invites. |
| `Accounts` | Tenant | Sessions, refreshes and API keys dominate the write rate and belong to the account's organization context (see below). |
| `Recovery` | Tenant | Account and organization recovery, scoped to the organization. |
| `Approvals` | Scoped | An org-scoped approval lives in that tenant's shard; a cluster-wide one in the root. |
| `Deployments` | Scoped | A deployer grant within an org is tenant; the cluster owner and global policy are root. |
| `Updates` | Scoped | An org's update policy is tenant; the cluster update policy is root. |

`Accounts` is the subtle one. An account is a **cluster-wide identity**, but the
write-heavy part — sessions, refreshes, API keys — is most of the control
plane's write rate, and each belongs to the account's organization context, so
the area places as `Tenant`. The identity records a tenant needs (does this
account exist; is this passkey registered) are read across shards or cached, the
same cross-shard read `CreateApp` already needs for the fleet quota and the
release. This coupling, not the area boundary, is the whole argument for tenant
sharding.

### Step D: sessions

Sessions are the largest single write source, and a login that must append to a
global log is exactly the bottleneck tenant sharding removes. Two complementary
moves, both compatible with O2:

- **Fold session and refresh writes into the tenant shard** so a login writes
  only to one organization's group, not a global one.
- **Make revocation a leased check** (O2's model): a session is judged against
  the tenant shard's state within a freshness bound, so a login needs no global
  round. The revocation-latency bound is the same governance trade O2 documents.

## Cross-shard invariants

The migration is only sound if these hold across the root/tenant split. They are
the acceptance criteria for the real implementation:

1. **A tenant read of root state is at least as fresh as the rule requires.** The
   fleet quota and a release are read from the root group (or a cached copy with
   a bounded staleness that governance accepts), never a stale tenant-local
   guess. This reuses O2's read-index machinery per group.
2. **A command that writes one shard and depends on another's state judges that
   dependency at a read index**, so two nodes applying the same tenant log reach
   the same decision — the determinism rule (`crates/node/CLAUDE.md`, "Apply
   reads only the log") must still hold **within** each shard's log.
3. **Identity is global, authority is per tenant.** An account exists
   cluster-wide (root or a replicated index); whether it may act in an
   organization is the tenant shard's state. Authority is still judged twice
   (API before the ceremony, `apply` on every replica), now in the owning shard.
4. **Cross-tenant operations have a home.** Moving an app between organizations,
   or a cluster-wide approval, is a root-group operation or a two-phase operation
   the root coordinates; it never writes two tenant logs without a coordinator.

## Membership and placement

Each tenant shard is its own Raft group: three voters grown across failure zones
exactly as the system group does today (`grow_voters`, `membership::SYSTEM_VOTERS`).
The root group stays three voters. Placement of a tenant shard's voters reuses
the app-placement machinery (`placement.rs`) so a tenant's leader need not sit on
the same node as another's — the point of the exercise. O1 (the confirm window
off the heartbeat batch) and O3 (initial-leader spread) already make many small
groups affordable, which is what a shard-per-tenant fleet is.

## The migration: a hard, versioned cutover

Splitting the system log is a stored/replicated shape change, so it follows the
compatibility rules exactly (`docs/src/content/docs/operate/compatibility.mdx`,
`docs/src/content/docs/protocol/upgrades.mdx`):

- **Feature gate.** The new log shapes (a tenant-shard entry, a root/tenant
  routing record) are each a `Feature` in `system::cluster_version::FEATURES`
  with the release they ship in, refused `409 FEATURE_NOT_ACTIVE` below the
  cluster version. Old and new nodes share the single log through the rollout
  until the cluster version rises.
- **Declared cutover.** The point where the single group stops taking tenant
  writes and the shards take over is a one-way door: a `[[cutover]]` entry in
  `crates/node/api-deprecations.toml`, `!` in the release PR's title, and mdma's
  `CUTOVERS` line. Before the cutover the shards are shadow-built and verified;
  after it, the single group holds only root state.
- **Format versions.** A new entry shape raises `ENTRY_FORMAT`; the system
  group's snapshot gains the routing record, raising `SNAPSHOT_FORMAT`, with a
  reader for the old (single-group) shape and a test that reads it.
- **Upgrade-path case.** A cluster on the pinned release
  (`.github/upgrade-from`) with data written to the single group rolls onto a
  build that shards, and reads every tenant's state back — a new case in
  `crates/node/tests/fault/upgrade_cases/`, and a `DeepCase` for the
  user-visible multi-tenant behaviour.

The migration itself: a one-time split that reads the single system state and
writes each organization's slice into its new tenant group, leaving cluster-wide
state in the root group, coordinated by the root leader while the cluster version
holds the feature inactive for writers. The shards are built and digest-checked
against the source before the cutover makes them authoritative.

## The ladder (and where each step sits)

| Step | What | Scales with | Status |
| --- | --- | --- | --- |
| A | Leased authz: access served locally within a freshness bound (= O2) | removes read pressure entirely | **landed** (`Config::sys_read_lease`) |
| B | Shard by area | — | **not recommended**: the seam shears coupled commands (above) |
| C | Shard by tenant + root group | control-plane **write** rate | **this design** |
| D | Fold session writes into the tenant shard / leased revocation | login rate | folded into C |

Do A first (done). Do C when the control-plane **write** rate — mostly sessions
and app/org creation — outgrows one three-voter group, folding in D. Treat B as
an interim only; it does not scale with tenants.

## Scope classification (the first real obstacle)

Routing a command needs its [`Scope`]: which organization (if any) owns the
change. The obstacle, found while wiring this up, is that **scope is not a pure
function of the command**. Some commands name their organization directly
(`CreateOrg`, `UpdateTeam`, an org-scoped approval). Many do not: `CreateApp`
carries an `AppRecord` whose org is inside it, but `UpgradeApp`, `MoveApp`,
`ScopeApps` and the session/recovery commands name an **app id** or an **account
id** whose owning organization is only known by **reading system state**. So the
scope layer models four cases — `Cluster`, `Org(id)`, `OfApp(id)`,
`OfAccount(id)` — and resolving the last two to a tenant is a **read of the
state**, i.e. a cross-shard read once the owning org lives in a different shard
than the command is routed from. This is the same coupling that makes `CreateApp`
read the fleet quota and the release, and it is why the migration is staged
around the cross-shard-read design rather than a mechanical log split.

## What was in code first

This was the first slice, inert. The merged code has no gate: `shard_for(tenant)`
routes a command whose organization resolves to that organization's tenant
group, `ShardId` adds `Session(k)`, `Scope` is `Cluster` | `Org` | `OfApp` |
`OfAppInvite`, and the node maps a shard to its group (`Node::system_shard`).
As first landed, `crates/control-plane/src/system/shard.rs` was the routing layer, gated off:

- `ShardId` (`Root` | `Tenant(OrgId)`); `Scope` (`Cluster` | `Org` | `OfApp` |
  `OfAccount`); `Placement` and `area_placement(Area)` (the area table above).
- `tenant_of(scope, resolve_org)` resolves a scope to its owning organization,
  reading state through `resolve_org` for the `OfApp`/`OfAccount` cases (the
  cross-shard read; a `|_| None` resolver leaves it unresolved for now).
- `shard_for(active, tenant)` is the **gate**: it returns `Tenant(org)` only when
  sharding is active and the tenant resolved, otherwise `Root`. So wiring it into
  the routers is behaviour-preserving until a later slice turns the gate on.
- `resolve(&ShardId) -> GroupId` returns the single `SYSTEM_GROUP` for every
  shard, so **routing is unchanged**; a later slice gives each tenant shard its
  own group id here.

All of it is unit-tested and inert — nothing calls it on the hot path yet.

### Landed since (hard cutover, PR #5559)

The cutover is built without a feature gate: genesis starts empty, so there is
no migration and no old-format reader; the single-group path is removed, not
gated. In code and validated on the in-process `it` cluster (687 node tests
green):

- `SystemCmd::scope()` — the exhaustive classifier (mirrors `area`), wired
  through `sys_propose`; the apply side checks the machine's role
  (`SystemMachine::role`) against the shard the command routes to
  (`SystemCmd::shard_in`), with the invariant *a command is applied by exactly
  the shard its write routed to* (first built as `shard::owns`, gone with the
  gate).
- `SystemState::tenant_groups` (root-owned `OrgId -> GroupId`) and
  `next_tenant_group`: every organization is allocated a tenant group id from a
  dedicated high range (`shard::TENANT_GROUP_BASE`, `1 << 32`) on all three
  creation paths (`CreateOrg`, a sign-up's personal org, a recovery import), so a
  tenant id never shifts an app group id and is never reused.
- `Node::ensure_tenant_group` + the reconcile loop: every system voter now forms
  and hosts each org's tenant group (mirroring `ensure_app_group`), so tenant
  groups are **real, replicating Raft groups**. `admit_raft` admits a tenant
  group's Raft messages by the system group's membership (a tenant group is
  placed on the system voters; its id is in the dedicated high range), which the
  in-process cluster proved necessary — without it the group cannot reach a
  quorum.
- **The identity keystone** (`SystemCmd::SeedTenant`): once a tenant group forms,
  the node seeds it with its org record and a projection of its members'
  passkeys, read from the root directory. The tenant then verifies its members'
  consent from its own log alone (`Proofs::consent_of` reads the member
  passkeys), so `apply` stays deterministic and no node trusts a peer's read —
  the resolution of the gating decision above, validated end to end
  (`an_orgs_tenant_group_is_seeded_with_its_record_and_members`, 689/689 `it`).

What remained then (since done: "The `Apps` flip" and "Session groups by session
id" below) was the routing flip itself: role-aware `apply`, and routing an org's
reads and writes to its tenant group. The mechanism is proven; the work is
breadth. The org record is read in **~128 places across ~20 files and six
command areas** (orgs, apps, updates, approvals, recovery, deployments, plus the
access gate, `GET /orgs` and the consent page). Each read either moves to the
tenant machine (the apply handlers of org-detail commands, which now hold the
org) or becomes a resolve-at-propose that bakes the membership fact into the
entry (the cross-area reads). This is the pervasive, cluster-validated core — the
last step, deliberately not landed in one pass.

## Migration plan (staged)

Each slice compiles, is behaviour-preserving until the one that flips the gate,
and is reviewed on its own. Ordered so the hard design (cross-shard reads) is
settled before any state moves.

1. **Routing layer, gated off** *(this slice)*. `shard.rs`: scope model,
   `tenant_of`, the gated `shard_for`, `resolve`. No caller yet.
2. **Scope extraction.** An exhaustive `scope_of(&SystemCmd) -> Scope` mirroring
   `SystemCmd::area`, classifying every variant (the enum is large; this is where
   the per-command org lookup for `OfApp`/`OfAccount` is pinned down). Tested
   per-variant against the state the lookup reads.
3. **Wire the seam into the routers, still gated off.** `system/routing.rs` and
   `Node`'s system read/write paths ask `resolve(shard_for(active=false, …))`,
   which is `SYSTEM_GROUP` for every command — a no-op that removes the
   dead-code marker and proves the integration points.
4. **Cross-shard reads.** The mechanism for a tenant shard to read root state
   (fleet quota, a release) and owning-org lookups at a read index within O2's
   freshness model. This is the keystone; everything above is cheap, this is not.
5. **Tenant-group lifecycle.** Creating, opening, placing (reusing
   `placement.rs`/`grow_voters`), moving and retiring a per-tenant Raft group of
   the `SystemMachine`; routing a tenant's commands and reads to it.
6. **The feature gate.** A real `Feature` in `system::cluster_version::FEATURES`
   with its ship release, refused below the cluster version — deliberately **not**
   added until this slice, because an entry in that release-versioned array is a
   compatibility commitment that belongs with the code that first proposes a
   tenant-sharding command, not with scaffolding.
7. **The state-split migration + cutover.** Read the single system state, write
   each org's slice into its tenant group, digest-verify each shard against the
   source, then the declared one-way cutover (`[[cutover]]`, `!` in the PR title,
   mdma's `CUTOVERS`) with its `upgrade_cases/` + `DeepCase`.

Slices 1–3 are behaviour-preserving plumbing; 4 is the research; 5–7 are the
migration proper and ship behind the gate and the cutover. This PR is slice 1.

Having the routing decision in one typed, tested place lets the rest of the node
be written and reviewed against shards before any state is actually split.

## S2: the `SystemState` partition

`SystemState` is one flat struct of ~56 fields. S2 assigns each to the **root**
machine (cluster-wide, one instance) or a **tenant** machine (one instance per
organization, holding only that org's rows). A tenant instance applies only the
commands whose state it owns; a command that reads another shard's state has
those values resolved at propose and carried in the entry (S4), so `apply` still
reads only its own shard.

The rule: **state keyed by, or scoped to, one organization is tenant; everything
else — the fleet, the package registry, compute accounting, cluster governance,
and the global identity/directory indexes every shard must look up — is root.**

### Field classification

| Group | Fields | Shard |
| --- | --- | --- |
| Fleet | `nodes`, `removed_nodes`, `node_epoch`, `next_group` | **root** |
| Packages | `packages`, `bundles`, `publishers`, `unbound_publishers`, `package_origins`, `price_table` | **root** |
| Compute | `pools`, `compute`, `next_run_seq`, `run_served`, `run_grants`, `released_runs` | **root** |
| Governance (cluster) | `governance`, `operator_key`, `operator_releases`, `operator_outbound`, `release_deadlines`, `deployers`, `cluster_owner`, `org_quotas`, `quotas` | **root** |
| Cluster markers | `cluster_version`, `current_rules_from`, `session_proofs_from`, `attributes_by_release`, `expires_proofs` | **root** |
| Proof lifecycle | `used_proofs`, `proof_expiry`, `proofs_forgotten_through` | **root** (cluster-wide replay dedup) |
| Sign-up | `sign_up_invites` | **root** |
| Identity directory | `accounts`, `credentials`, `recovery_keys`, `activity`, `account_recoveries`, `backup_keys` | **root** (an account is a cluster-wide identity) |
| Org structure | `orgs` (members, teams), `invites` | **tenant** |
| Apps | `apps`, `app_invites`, `delegations`, `app_file_bytes`, `deployments`, `deployment_secrets` | **tenant** |
| Session family | `refresh`, `revoked_sessions`, `revoked_at`, `rotated_refresh`, `api_keys` | **tenant, by org context** (see below) |
| Byte charges | `payer_file_bytes` (keyed by `SystemState::quota_payer`: the app's org, or its deployment's owner) | **tenant** |

### The crux: identity is root, sessions are tenant

The session family (`refresh`, `rotated_refresh`, `revoked_sessions`,
`revoked_at`, `api_keys`) is the **largest write source**, so it is exactly what
sharding must move off root — but each entry is tied to an **account**, which is
a cluster-wide identity (`accounts`, `credentials`, `recovery_keys` stay root as
a directory, since an account can act in several orgs).

Resolution: **a session shards by the organization context it is minted for.** A
sign-in scoped to an org (or to an app, which belongs to an org) mints its
session in that org's tenant shard; an account-level session with no org context
(cluster-wide operations) lives on root. This moves the hot session writes to the
tenants while keeping account identity a single root directory. The cost is the
access-gate read (S6): authorizing a request reads the **account identity from
root** and the **session/refresh record from the acting org's tenant** — a
cross-shard read at a read index, within O2's freshness model. A session cannot
span two orgs without re-minting; account-level actions fall back to root.

### What the partition forces

- **`apply` / `authorize` become role-aware.** `SystemCmd::area` already groups
  commands; each command applies on the shard that owns its state. A root command
  on a tenant instance (or vice-versa) is a routing error, not a no-op.
- **Resolve-at-propose (S4) for every coupled command.** `CreateApp` (tenant:
  `apps`) reads `quotas`/`org_quotas` (root) and the `orgs` membership (its own
  tenant) and the release (root `packages`); the leader reads root at a read
  index and bakes the quota and release facts into the entry.
- **The `IN_MEMORY` checkpoint splits.** The system machine checkpoints its whole
  state in each snapshot; after S2 each shard checkpoints only its slice, so
  `Machine::snapshot`/`restore` and the snapshot format carry a shard tag.
- **`next_group` stays root** (one id allocator), so tenant group creation (S3)
  asks root for the new group id.
- **`used_proofs` stays root** so a proof cannot be replayed on a second shard;
  a tenant decision's proof check is a root read at propose.

### Decisions (resolved)

- **Session org-scoping — yes.** A session is minted bound to the org it acts in
  and shards to that org's tenant group; account-level and cross-org operations
  fall back to root. The sign-in API's contract gains the org a token names, and
  a principal acting in several orgs holds a session per org. This is what moves
  the hot write load off root.
- **`activity`, `account_recoveries`, `backup_keys` — root.** They follow the
  cluster-wide account identity, so the recovery and activity paths stay
  single-shard (no extra cross-shard read).
- **`payer_file_bytes` — tenant, no discriminator.** The payer is the
  organization (`SystemState::quota_payer(app)`, `app.org` unless a deployment's owner pays): the map is a per-org rollup of
  file bytes, so it is tenant-owned keyed by org. Charging it reads the cluster
  `quotas` and the operator's `org_quotas` from root at propose (the `CreateApp`
  pattern).

## Implementation plan (S2–S8)

Concrete build order with the files and functions each slice touches. The hard
constraint, proven while building S1: **S2 + S3 + S5 must land as one unit** —
role-aware `apply` either breaks every org/app command (if it refuses them before
tenant groups and routing exist) or does nothing (if it doesn't). So the "core"
below is one coordinated change, validated on a live cluster; S4 interleaves with
it, and S6–S8 follow.

### S2 — role-aware `SystemMachine` (`system.rs`)

- Add `role: ShardId` to `SystemMachine` (`Root` | `Tenant(OrgId)`);
  `SystemMachine::new(cluster, role)`. Keep one `SystemState` type (code reuse),
  but each instance only writes the fields its role owns (the partition table
  above).
- `SystemMachine::run`/`apply` dispatch by `SystemCmd::area` + `role`: a root
  instance applies root-owned commands, a tenant instance its org's. A command on
  the wrong role is a routing bug (S5 guarantees it won't arrive), logged and
  failed, never applied as a no-op.
- `authorize` reads only this shard's state plus the facts baked into the entry
  (S4). No live cross-shard read inside `apply` — the determinism rule holds.

### S3 — tenant-group lifecycle (`node.rs`, `system/orgs.rs`, `placement.rs`)

- Root state gains `tenant_groups: BTreeMap<OrgId, u64>` (root-owned). `CreateOrg`
  apply (root) allocates a group id from `next_group` and records the mapping;
  `DeleteOrg` removes it.
- The node watches the root applied log; when the root state names this node a
  voter of a tenant group it does not host, it calls
  `engine.start_group(gid, SystemMachine::new(cluster, Tenant(org)))` and places
  voters across zones (`placement.rs`, `membership::grow_voters`, reusing the
  app-group machinery). At startup it opens every tenant group it should host.
- `Node::system_shard` already resolves `Tenant(org)` → the hosted group;
  populate `Node::tenants` here.

### S4 — resolve-at-propose (`system.rs`, `api/apps.rs`, `node.rs`)

- For each coupled command, the entry node reads its cross-shard dependencies at
  a system read index and bakes the values into the `SystemCmd` variant before
  proposing. `CreateApp`: read root `quotas`/`org_quotas` (the quota) and root
  `packages` (the release facts); the tenant `orgs` membership is this shard's own
  read. Add `quota_snapshot` / `release_facts` fields to `CreateApp` (and the
  equivalent to `UpgradeApp`, `InstallPackage`, …); `apply` checks the logged
  values, so every replica reaches the same answer.
- This is the standard "a leader may measure, then logs what it saw" pattern
  already used across `system/*`.

### S5 — route each command/read to its shard (`node.rs`, `api/*`)

- Implement `scope_of(&SystemCmd) -> Scope`, exhaustive over the enum (mirrors
  `SystemCmd::area`). For `OfApp`/`OfAccount` the owning org is read from the root
  directory at propose.
- `Node::sys_write`/`sys_propose` compute `scope_of(cmd)` →
  `shard::shard_for(true, tenant_of(scope, root_lookup))` → `system_shard` → write
  to that group. Reads that target tenant state (`sys` callers) take a scope; root
  reads stay on root.
- Genesis starts empty, so there is no bulk migration: new orgs create their
  tenant group (S3) and their commands route there from the first.

### S6 — access gate across shards (`node.rs`, `api.rs`)

- `Node::sys_fresh`/`sys_round` become per-shard (one read-index round per shard a
  request touches, under O2's lease model). The gate reads the account identity
  from root and the session/membership from the acting org's tenant, each fresh.
- `api::gate`/`principal` carry the request's org context so the membership read
  targets the right tenant.

### S7 — per-shard snapshots, recovery, backup (`log/machine.rs`, `backup.rs`, `recovery_disk.rs`)

- Each system shard is an `IN_MEMORY` machine checkpointed in its own snapshot;
  raise `SNAPSHOT_FORMAT` to tag a snapshot with its shard. Backup, recovery and
  `restore` iterate every system shard (root + tenants), not only group 1.
- Replace the remaining `SYSTEM_GROUP`-single assumptions (`member_addr`,
  `status`, `subscribe_applied`, metrics) with per-shard or root-only forms.

### S8 — tests, flip on, delete the old path (`tests/`)

- Multi-tenant cluster tests (`tests/it/`): two orgs' state lands in different
  groups led by different nodes; a cross-org operation is root-coordinated;
  failover of a tenant group keeps its org's control plane; a cross-shard access
  read is fresh under the lease. Process-suite tests for placement and failover.
- Fix the existing suite (much of it assumes one system group), then remove the
  single-group fallback: sharding is the only path.

### What validates where

The in-process cluster harness (`tests/it/cluster.rs`, real Raft + sealed
channels) proves functional correctness of each slice; **failover, placement
across zones, and split-brain safety of tenant groups need real `merod`
processes** (`tests/fault/`) and a multi-node deployment. That cluster validation
is why S2–S5 land as one reviewed unit on infrastructure this design note's
author did not have — it is the gate between this plan and production.

## Bring-up findings (cutover on, measured on the in-process cluster)

Turning the gate on (`shard::ACTIVE = true`) and running `component_cluster`
surfaces one dominant, well-understood failure, diagnosed command-by-command on
a live three-node cluster:

- **Org-scoped commands route correctly, invite commands do not.** Every
  `SystemCmd` whose `scope()` names its org explicitly (`CreateTeam`,
  `SetOrgRole`, `RemoveOrgMember`, …) routes to and applies on the org's tenant
  group — verified. But `CreateInvite` and `RedeemInvite` carry `Scope::Cluster`
  (they have no `org` field; the org is only reachable through the invite token),
  so they route to **root**. A redeemed member is therefore written into the
  **root** copy of the org and never the tenant copy. Reads go the other way: the
  access gate (`api::reaches` → `Node::org_of`) reads the org from its **tenant**
  shard, so the new member is absent from the org the gate judges against and
  every call/view/event for them is refused `404 NOT_FOUND` ("no such app" —
  `may_reach` with the member missing). This single gap accounts for the bulk of
  the `component_cluster` failures under the cutover (each builds membership via
  an invite, then exercises it).
- **The fix is C4 for the invite/membership family.** Route `CreateInvite` and
  `RedeemInvite` to the org's tenant so the invite record, its `uses_left`
  bookkeeping and the membership change all live on the one shard the gate reads.
  The one obstacle is that an invite **token names no org**: `RedeemInvite`
  cannot compute its tenant from the command alone. Resolve it at propose through
  a small **root-held `invite_org` directory** (`invite_key → OrgId`): the
  create-invite API writes the directory entry on root and the invite record on
  the tenant; the redeem API reads the directory to find the org, then routes
  `RedeemInvite` to that tenant, where it validates and decrements the tenant's
  own invite record and adds the member. The directory is routing metadata only
  (never decremented), so it introduces no second source of truth for
  membership. The same shape covers the other token-keyed, org-agnostic commands
  (app invites, and — once `Accounts`/`Recovery` flip — sessions and recovery).
- **But routing redeem to the tenant reaches the credential gate.**
  `RedeemInvite` applied on the tenant must (a) verify the redeemer's **consent
  proof** and (b) register the redeemer — both of which need that account's
  **identity** (its passkeys), which lives in the **root** account directory. The
  redeemer is, by definition, not yet a member, so the tenant seed has not
  projected them. This is the same blocker as the first open question below
  (verifying a credential inside a tenant), reached from the membership side. So
  the control-plane **membership path forks**, and the choice is a design/security
  decision, not an implementation detail:
  - **(X) Membership authoritative on root, tenant mirrors it.** Keep every org
    structure write (roles, teams, invites, redeem) on root, where account
    identity already is, and extend the one-shot tenant seed into a continuous
    root→tenant projection so the gate's tenant reads see current membership.
    Simple, no new credential mechanism, invariant 6 (identity from proofs on
    root) untouched — but org-structure writes are **not** sharded; the write
    relief comes from apps, sessions, compute and recovery, not membership. It
    also means reverting the org-structure commands that currently route to the
    tenant back to root.
  - **(Y) Membership authoritative on the tenant.** Route the whole org family
    (including invites/redeem) to the tenant for full write-sharding, which
    requires the **signed credential binding** below so a tenant can verify, from
    the entry alone, that a baked account/credential is authentic — without it, a
    faulty or compromised leader could forge consent. This is the higher-ceiling
    option and the one the rest of this note assumes, but it is gated on that
    security primitive.

  The slice landed so far (org read-routing, tenant lifecycle, role-aware apply,
  `CreateApp` org-bake) is compatible with either fork; the fork only decides
  where the invite/membership **writes** go.

### Progress with the cutover on (fork Y, attestation-level binding chosen)

The cutover was taken down fork **Y** with the binding trusted at the
**attestation** boundary the rest of the system already uses (per-node receipt
keys, the leader's logged measurements, the shipped tenant seed); consent is
always re-verified from the baked passkey. Landed and verified (each slice green
with the cutover off, so all behaviour-preserving until the final flip):

- **Invites and redemption on the tenant.** `CreateInvite` stores the invite on
  the org's tenant group; a root `invite_org` directory (`BindInvite`) maps the
  bearer token to its org so `RedeemInvite` routes there, carrying the redeemer's
  account identity so the tenant registers them from the entry. A sign-up through
  such an invite redeems it on the tenant **before** root creates the account, and
  root admits the account only once its mirror of the org holds it as a member
  (`accounts::reserved_org`), so one use admits one account however many sign-ups
  present the token at once (regression:
  `sign_up::a_single_use_org_invite_admits_one_of_many_sign_ups_at_once`: 7
  accounts from a single-use invite before). The directory entry is dropped
  (`UnbindInvite`) once the tenant no longer holds the invite (used up or revoked)
  and every member the tenant admitted to the org has an account on root
  (`Node::unbind_if_spent`): a sign-up whose use is spent but whose `CreateAccount`
  has not committed still needs the entry, so the last of them to make its
  account unbinds it (regression:
  `sign_up::an_org_invite_redeemer_still_waiting_gets_its_account_after_the_last_use`).
  A sign-up that never finishes leaves a member without an account, which keeps
  the org's invites spent meanwhile bound; such an entry admits no one: root
  admits only a member the tenant registered, and the tenant refuses a
  redemption of an invite it no longer holds. The peer-forward
  handler routes a forwarded command to its shard; the component host functions
  (`org-role`, `in-team`, `orgs-of`) read the org from its shard.
- **Access gates read the org from its shard.** `Node::sys_with_org` hands a gate
  the root state and the org from its tenant together; the release-approval,
  upgrade-policy, recovery, backup-key, egress, usage, team and app-transfer
  gates route through it, plus the invite list/revoke readers that moved with the
  invite records.
- **App-management commands bake the org.** `TransferApp`, `SetAccess`,
  `SetAppMetadata` (and `OfferApp`) carry the app's organization — or, for an
  offer, the release's serving organizations — read from their shards at propose,
  so `apply` on the root group re-judges membership against them.
- **Release visibility fans out across shards.** `member_of_with` /
  `sees_release_with` / `package_used_with` take an `extra` map of organizations
  the node resolved from their tenant groups; the install, registry-install,
  offer and upgrade gates build it with `Node::release_org_view`. A member can
  see and instantiate a private release their organization serves.

This cleared the `component_cluster` failures under the cutover. The
**deployment-serve fan-out** then landed, closing the last genuinely
cross-tenant read on the hot paths:

- **Deployment serving across customers (landed).** The read-path serve gates —
  the offered-bundle resolver (`api/packages.rs`), the unit-member view
  (`api/apps.rs`) and the available-update gate (`api/upgrades.rs`) — fan out
  over a deployment's customer organizations with `Node::deployment_serve_view`
  (the owner org plus every serving org of its offered releases, each read from
  its tenant) and judge the serve with `SystemState::offer_serves_with` /
  `acts_for_with`, the `release_org_view` shape widened from one release's orgs
  to a deployment's customers. The apply-side serve check (`within_deployment`,
  run on the root group for `UpgradeApp`) needs only the deployment **owner**
  org's owner/admins, which the root copy carries from `CreateOrg`, so it stays
  single-shard and correct.
- **The org record is split by field.** An org's membership and teams live on
  its tenant (the `Orgs` area is flipped); its upgrade runs and pending upgrades
  live on root (the `Updates` area is not). The org upgrade-run reads
  (`org_upgrade_status`, `org_upgrade_retry`, `run_may_move`) take membership
  from the tenant and the run record from root accordingly.

### Measured under the cutover (in-process `it` cluster)

With `shard::ACTIVE = true` the whole `it` suite is **green run isolated**
(every area — `component_packages`, `consent_page`, `org_app_teams`,
`component_files`, `deployments`, the apply-side upgrade/move and
release-authority tests — passes at `--test-threads 1`). The failures seen in a
4-way-parallel full run are **load-induced**, not logic: each test now forms an
extra per-org tenant Raft group, so the added CPU and memory tip timing-bounded
tests (attestation, restore, peer-TLS, rooms) over their budgets under
contention. The cutover default stays `false` so CI (which runs the suite
parallel) is unaffected; turning it on fleet-wide is the S8 slice, which needs
the tenant-group overhead folded into the test harness's parallelism and the
remaining areas (`Apps`, `Accounts`, `Recovery`, `Deployments`, `Updates`)
flipped — only `Orgs` is flipped today (`shard::flipped`).

**Remaining, narrow and not reached by the current suite:**

- **A post-creation admin managing a deployment.** Apply-side `within_deployment`
  reads the deployment owner org from the **root** copy, which holds the owner
  and the creation-time members but not members added later on the tenant. A
  deployment whose serve decision turns on an admin added **after** org creation,
  where the owner itself lacks the release's visibility, would be judged on a
  partial member set. The clean fix is a continuous root→tenant membership
  projection (or baking the serve flag into `UpgradeApp`, the `owner_in_org`
  pattern); it is an edge the suite does not exercise and is noted for review.
- **The legacy `sees_release` branch** (releases recorded before `visibility`)
  still scans all organizations on root; a genesis-sharded cluster records
  visibility on every release, so it is unreached there, but it is not sharded.
- **The deployment customer report** (`api/deployments.rs`) aggregates member
  counts across every customer organization — the same fan-out, read-only.

### The governance areas stay on root: the split organization record

Auditing `Approvals`, `Updates` and `Deployments` for the scoped flip (route an
org-scoped command to its tenant) found that **none of them can move before
`Apps`**, and that the `Orgs` flip had left a class of break in them with the
cutover on.

**Why they cannot move yet.** Their state is read by commands that apply on root
and by root's own derived indexes:

- `Updates` writes `upgrade_policy`, `app_upgrade_policies` and
  `pending_upgrades` on the organization record; `UpgradeApp` (`Apps`, root)
  reads all three, and `SetUpgradePolicy` itself reads the org's apps (`apps`,
  root) to prune policies of deleted apps.
- `Approvals` writes `approved_releases`, `outbound_approvals` and `egress_off`
  on the organization record (and `egress_off` on an `AppRecord`); root's
  Raft-admission index (`routing::group_may_hold`, `release_may_hold`) reads the
  release approvals, and the outbound gate reads the egress switch through root
  (`SystemState::egress_off`).
- `Deployments` writes `deployments`/`deployment_secrets` (tenant-owned per the
  S2 table) but every command reads `deployers`, `governance` and
  `cluster_owner` (root), and `UpgradeApp`/`CreateApp` (root) read
  `deployments` to judge an instance from a deployment.

Moving any of them first would turn each of those root reads into a cross-shard
read inside `apply`. They move **with or after `Apps`**, not before it.

**The decision: one organization record, written by two shards.** Until its
area moves, each field of `Org` is owned by the shard whose area writes it:

| Written on | Fields | By |
| --- | --- | --- |
| tenant | `name`, `members`, `teams`, `default_capabilities`, `capabilities`, `metadata`, `member_metadata`, `all_apps`, `personal`, `allow_guests`, `allow_public_links` | `Orgs` |
| root | `approved_releases`, `outbound_approvals`, `egress_off` | `Approvals` |
| root | `upgrade_policy`, `app_upgrade_policies`, `pending_upgrades` | `Updates` |
| root | `upgrade_runs` | `Apps` (`StartUpgradeRun`/`FinishUpgradeRun`) |
| root | `recovery` | `Recovery` |

Two mechanisms make that consistent:

1. **Readers merged the record** (`Org::with_root_fields`, applied by
   `Node::org_of` with the cutover on; removed once the `Apps` flip below made
   the tenant authoritative for the whole record): the tenant's record with the root-written
   fields taken from root's copy. Before this, a page or gate that read the
   organization through `org_of`/`sys_org` showed the tenant's never-written
   governance fields — `GET /orgs/{org}` answered `egressOff: false` after egress
   was turned off, and `GET /orgs/{org}/upgrade-policy` the default policy after
   one was set.
2. **Root-applied governance commands carry the actor's standing**
   (`Org::standing_of`): the actor's role and organization-wide capabilities —
   and nothing else — projected from the tenant at propose. `apply` judges
   membership against it (`SystemState::org_judged`, and the `_with` readers over
   `SystemState::judged_orgs` for the deployment commands, which may read several
   organizations). Without it, `apply` on root judged the actor against root's
   copy of the organization, which holds only what `CreateOrg` wrote, so **an
   admin added after the organization was made could not set its egress, approve
   its outbound hosts or releases, set its update policy, approve or undo an
   upgrade, or manage its deployments** — refused at `apply` after the API gate
   (which reads the tenant) let them through and asked for their passkey. The
   projection keeps the entry small whatever the organization's size (baking the
   whole `Org`, as `CreateApp`/`TransferApp` do, scales with its members, teams
   and metadata toward `MAX_ENTRY_BYTES`). Carried by `SetUpgradePolicy`,
   `ApproveUpgrade` (the actor and the first approver), `UndoUpgrade`,
   `SetEgress`, `SetReleaseApproval`, `SetOutboundApproval` (in the scope's
   organization and every organization the package's releases serve, which
   decide the release it reads), and every deployment
   command that judges an actor (`GrantDeployer`, `RevokeDeployer`,
   `CreateDeployment`, `OfferApp`, `WithdrawApp`, `DeleteDeployment`,
   `OfferDeployment`, `AcceptDeployment`, `CancelDeploymentTransfer`,
   `SetDeploymentSecret`, `ClearDeploymentSecret`), and, from the
   `carriedStandings` feature on, `SetBackupKey`, `BindPublisher`,
   `HandOverPackage` and the commands that add and
   remove a package's or an app's origin (an app's with its teams, which hold
   its owner: `Org::standing_on`). The field is absent with the
   cutover off, so those entries keep their bytes. Its trust is the baked-`org`
   trust of `CreateApp`: the attested leader read it; the consent signature is
   still verified against root's credential.

Regression tests: `tenant_governance::an_admin_who_joined_later_governs_the_organization`
and the existing `deployments::accounts_and_organizations_own_deployments_their_managers_change`
(a member granted `MANAGE_PACKAGE` after the organization was made creates
and manages its deployment). Both are green with the cutover off and showed the
breaks below only with `shard::ACTIVE = true`, where both failed on this branch
before these fixes — so the earlier "whole suite green with the cutover on"
measurement did not hold at the branch head.

**Three breaks in the `Orgs` flip itself**, found by the same reproduction
before it reached the governance commands (an organization could not gain a
member with the cutover on):

- **`SetOrgRole` judged a new member against the tenant's account directory**,
  which holds only the accounts `SeedTenant` projected: adding anyone not yet a
  member was refused `unknown account`. It now carries the member's account
  from root (`member`) and the tenant registers it, as `RedeemInvite` already
  registered its redeemer.
- **Redeeming an invite read the root `invite_org` directory without a read
  index**: on a node that had not applied the invite's `BindInvite`, the
  redemption found no org, routed to root, and was refused as an invite that
  never existed. The redeem path now reads it fresh.
- **`Node::sys_prejudge` judged every command on the root machine**, so an
  `Orgs` command was prejudged against root's copy of the organization (a later
  admin's invite or role change refused before it was proposed). It now judges
  on the shard the command routes to.

**Still open in the same class (not fixed here):**

- **The `Orgs` flip still breaks with the cutover on.** Measured on nine
  modules run isolated at `ACTIVE = true` (`egress`, `deployments`, `deployers`,
  `approval_bypasses`, `instance_orgs`, `org_member_security`,
  `tenant_governance`, `access_gate`, `org_app_teams`): 30 of 70 tests failed
  at the branch head, 21 after this slice (one more, `access_gate::a_call_costs_one_system_read_round`,
  is timing-flaky and passes alone on both builds). By symptom:
  - *tenant commands that read root-only state*: team-member changes refused
    `unknown account` (the tenant holds only seeded/joined accounts; the
    `SetOrgRole`/`RedeemInvite` pattern of carrying the account applies),
    app-team commands refused `no such package` and organizations left in
    `legacy` mode (`CreateTeam`/`ScopeApps` read `packages` and `apps`, root),
    and `org_app_teams` follow-ons (`no such app`, absent team ids) — most of
    `org_app_teams` and the `access_gate` grant/revocation tests;
  - *`no such organization` from an app or package path* (two `deployments`
    tests) and *a private release unread* (`deployers::a_release_shows_its_kind…`);
  - *`approval_bypasses::forged_credentials…`*: reads an invite's key from the
    root log, where the invite no longer is;
  - *`deployments::an_instance_shows_its_update_and_who_may_approve_it`*: the
    approver list read on root.
  Each needs the §3 audit (scope, bake, route readers); none is a load failure.

- **Credential sync** (closed by the `Apps` flip's replica): a member's
  passkeys reach the tenant when it is seeded or when they join
  (`member`/`redeemer`), and since then `SyncTenantRoot` also carries the
  tenant's members' accounts as root's directory holds them
  (`RootRecord::Account`), so a passkey added or removed later reaches the
  tenant before the next command routed to it.

- **Freshness.** A standing is read from the local tenant replica (`sys_org`),
  not at a tenant read index: a demotion committed through another node may not
  have applied here yet. S6's per-shard fresh read must cover standings too.
- **Root-applied `Apps` commands still judge root's copy**: `DeleteApp`,
  `MoveApp`, `LinkApp`, `SetDelegation`, app invites and public links
  (`manages_grants_self`, `manages_app_self`), `RedeemAppInvite`'s
  `guests_allowed` (a tenant-written setting read on root), `UpgradeApp`'s
  approver check (`approves_upgrades` on the run's approver) and its second
  approver (`approval_live`). The same standing, or the `Apps` flip, closes them.
- **Multi-organization reads on root**: `reads_release`'s instance branch (a
  private release read because the actor reaches an instance that runs it — its
  serving-organization branch is judged on standings, `reads_release_with`; the
  instance branch needs the organization's teams, which a standing leaves out
  on purpose, since dropping them would widen a guest's reach), `offer_serves` in
  `AcceptDeployment` (every member of the owner organization),
  `InstallPackage`/`PutBundle`'s `may_deploy` (an organization's deployer grant),
  the updates hub (`consent_page::updates::hub_model`, every organization the
  person approves updates of) — each reads the membership of organizations the
  command does not name, which a single projection cannot carry.
- **Tenant-applied `Orgs` commands reading root-written fields** (for example a
  rule that consults `recovery`) read the tenant's copy; none was found in the
  audit, but a new one must merge or bake.

## The `Apps` flip: tenants authoritative, root mirrors (decided)

The governance audit above showed the `Orgs`-first order leaves commands that
write both shards: `ScopeApps` (an `Orgs` command) writes the organization's
teams *and* its app records' access; `MoveApp` (an `Apps` command) writes two
organizations' teams and the app record; `SetEgress` writes the organization or
one of its apps. Baking reads in at propose cannot fix a write to two shards. The
decision is to move the rest of an organization's state to its tenant, and to
keep on root only what cluster-wide machinery must read, as a mirror.

**Ownership.** A tenant group is authoritative for everything scoped to its
organization: the organization record (all fields, governance ones included),
its app records (`apps` of that org), `app_invites`, `app_file_bytes`,
`payer_file_bytes`, the deployments the organization owns and their
`deployment_secrets`. The `Apps` area and the org-scoped commands of
`Approvals`, `Updates` and `Deployments` route to the tenant
(`SystemCmd::scope`); the cluster-wide commands of those areas stay on root.
With the whole record on one shard, the merge of root-written fields and the standings
of the governance commands become unnecessary for the moved commands (they stay
for root-applied commands that judge membership, e.g. `InstallPackage`).

**Root mirrors.** Root keeps `orgs` and `apps` as **mirrors** of the tenants'
records, written only by node-made follow-on entries (`MirrorTenant`, carrying
an organization's record, its apps and their invites, `None` for one dropped), never by a client
command. Root's own machinery reads the mirror:
Raft admission and the app-group routing index (`routing.rs`), which node hosts
which app group, placement and replica moves, bundle garbage collection, alias
resolution, and the cluster-wide quota counts. The mirror holds only what root
reads: an organization's own metadata stands in as a placeholder of the same
size (`tenant_sync::root_view`), so a write root does not read (a
`SetOrgMetadata` that keeps the size) costs root no entry. After a tenant write
the node compares root's mirror with the tenant (`tenant_sync::mirror_diff`)
and writes a `MirrorTenant` only when they differ, before it answers, so a
client that creates an app and then calls it finds the group hosted; the
tenant's leader does the same from the reconcile loop as a backstop (the
`SeedTenant`/`SyncTenantMarks` pattern). **Authority is never
judged on the mirror**: a root-applied command that judges membership carries
the actor's standing read from the tenant at propose (as the governance
commands do now).

**App group ids.** `CreateApp`, `RestoreApp` and `UndoUpgrade` allocate new
group ids; with apps on the tenant, the tenant allocates them from its own range
(`shard::tenant_app_groups`: a fixed-size block per tenant, after the tenant
group ids), so no cross-shard allocator round is needed and two tenants never
collide. The seed says where a tenant counts up from (`Apps::highest_group_of`). Root's `next_group` stays
for groups root itself makes (none once apps move).

**Root's registries, replicated into each tenant.** A tenant-applied `Apps`
command reads a great deal of root state — the package registry and bundles
(release facts, `ships`, signer pins, private-release visibility), the fleet
(replica nodes), the cluster governance and quotas, the deployers and cluster
owner. Baking each fact into each command (the `CreateApp { org }` pattern) does
not scale to `UpgradeApp`'s rules. Instead each tenant holds a **replica of
root's cluster-wide registries**, written by node-made `SyncTenantRoot` entries
(per record, so no entry nears `MAX_ENTRY_BYTES`), with the root index they
reflect; tenant `apply` reads them as it reads its own state, deterministically,
from its own log. A write that routes to a tenant first waits until the tenant
has synced the root index the request read (the root read index the access
gate already takes), so a package installed and then used in one session is
seen. The tenant also needs root's cluster-wide marks (`SyncTenantMarks`,
landed): its log is not root's, and without them it applied every command under
the earliest rules. Open cost: each tenant holds the registries in memory; at
fleet scale this replica should narrow to the records an organization uses.

**Two-phase operations.** A command that changes two organizations is split
into an entry on each tenant, driven by the node and completed by the reconcile
loop if the node fails between them:

- `MoveApp` (org A → org B): A's tenant applies the move out (judges authority,
  drops the record, keeps an outbound hand-off with the record and the target's
  baked facts); the node writes `AdoptApp { record }` to B's tenant, which
  places it under B's rules; A's hand-off is cleared once B's mirror shows it.
- An instance created in a customer organization from another organization's
  deployment reads the offer from the owner's tenant at propose (baked); no
  write reaches the owner.
- `DeleteOrg` (root directory) is followed by the tenant's own teardown.

**What landed** (each behaviour-preserving with the cutover off):
`SyncTenantMarks`; the tenant app-group blocks; `system/tenant_sync.rs` with
`SyncTenantRoot` (root's registries into a tenant) and `MirrorTenant` (a
tenant's records onto root), driven by the write path (`Node::sync_tenant`
before a tenant write, `Node::mirror_tenant` after it, on the leader that wrote
it, writing root only when its mirror differs) and by the reconcile loop as a backstop; the flip of `Apps`, `Updates` and
the organization-scoped `Approvals`/`Recovery` commands
(`SystemCmd::on_tenant`, `SystemCmd::tenant_in` resolving an app's or invite's
organization from root's mirror where a write routes and from the tenant's own
records where it applies); `Node::app` and `Node::sys_org` reading the
authoritative tenant when this node hosts it (root's mirror otherwise, and for a
tenant not seeded yet); prejudge waiting for a new organization's tenant; and
`Node::write_routed` for tests that forge log entries. Measured at
`ACTIVE = true` on the nine modules above: 64 of 70 pass (from 48 after the
governance slice), then more with the read and prejudge fixes. Then:

- **`MoveApp` in two tenants.** The move applies on the **target's** tenant,
  carrying the app's record, the source organization's record and its members'
  accounts (read from the source's tenant at propose) and root's accounting the
  quotas are judged by (`MovePayer`: file bytes and compute runs, loaded for the
  judgment and put back). It judges the move there and leaves it waiting
  (`waiting_moves`): the app, its people and their rows are not in the target
  yet, and nothing reads the entry but the move's end. The source's tenant then
  applies `ReleaseApp`, which carries what was judged (`JudgedMove`: the app's
  record and who comes along, at which role) and re-judges the same consent
  against its own records (the actor manages the app there). It refuses a record
  that changed since, or anyone who gained or lost the app
  (`CHANGED_WHILE_MOVING`); otherwise it drops the app and what the move dropped
  at the source, and notes in `moved_out` where it went and by which move.
  `LandApp` then puts the app and its people in the target, or drops the waiting
  entry when the source kept the app. The source's mirror tells root, which
  **re-homes** the app (its file bytes and compute runs to the target as payer,
  its origins forgotten) rather than deleting it, and the target's mirror then
  brings the record. While a move waits, the target's mirror says nothing of its
  app: root, which may name the target already, does not take an app that has
  yet to land for a deleted one. Root notes by which move it was handed the app
  (`moved_in`) until the target first reports it, and the target notes the same
  as the app lands, or as its group is seeded from root's copy. A target that
  knows nothing of that move, because its group went back to a state from before
  it, deletes nothing: root keeps the app and its data, which nobody reaches
  until the cluster is founded again from its backups, and which go when the
  target is deleted. This holds up to the target's first report of the app: one
  that goes back to before the move after that report deletes the app, as it
  does any app its group lost. A copy that a move of an earlier cluster version
  left in the target serves nobody while the app moves there (`Apps::in_use`).
- **A move always ends, and the source decides how.** The three writes run in a
  task of their own, so a caller who leaves does not stop them. If their node
  stops, the leader of the target's tenant ends every move it has seen waiting
  for 30 seconds. It asks the source with `KeepApp`: a source that still holds
  the app keeps it, and raises the app's `replicas_epoch` so that a `ReleaseApp`
  judged before is refused for good; one that let it go by this move says so.
  Once root was handed the app by this move the source is not asked: it may be
  deleted by then, or its id another organization's. Nor is it asked where root
  names the target by another move: the source let the app go by that one, so
  this one drops, and the app the target holds is in use again.
  Each entry carries the move's nonce, so ending a move twice, or a later move
  of the same app, changes nothing. A deleted app takes its note along, so an
  app that went away once and came back is deleted, not handed on.
- **People during a move.** Whoever loses their membership of the target, or
  their place in its app team, while a move waits is struck from that move, by
  whatever command: each is judged on what they held before it and after
  (`leave_waiting_moves`). A member the target leaves outside an app team it
  makes closed meanwhile is struck too; a landing that makes a closed team
  strikes nobody. Members keep the role the target gives
  them. Whoever only reads the app in the source gets a read-only row, or stays
  behind where the target has no app team to hold one. Whoever is in the target's
  app team already, by a row or because it is open, keeps what they may do
  there. A mover who is still an admin of the target when the
  app lands brings it with its owner as recorded, also one the target removed
  meanwhile: that owner keeps the name without its powers, as after any removal.
  A mover who is no admin there any more brings nobody in, and only then does an
  owner who is not at least a member lose the app to the target's owner. A
  recovery of the target hands the previous owner's apps to the new one, those
  on their way included. The target is not handed to a joint account while a
  move waits in it.
- **Neither side is deleted under a move.** The target's mirror names the moves
  that wait there (`Org::arriving`, in root's copy alone). The source is asked
  to let the app go only once root, read after the target judged, names the
  move, still names the source for the app and, where the app came to the source
  by a move, has the source's first report of it: root could not hand it on
  before. The node sends that report itself; where it cannot, the move is
  refused and the app stays (`SystemState::may_let_go`). And root deletes
  neither the target nor the source until the move ended or the app is the
  target's. The app lands only once root names the target for it. An
  organization's group that lost its majority for good is not restored alone:
  the operator founds the cluster again from its backups, which seeds every
  organization from root's mirror. A move that waited is then gone: the app is
  where root named it, in the target without the people of the move once the
  source had let it go.
- **A mirror never goes back.** A node reports to root only what the tenant's
  leader confirmed after root was read, and nothing when it cannot. Root's count
  of each mirror goes up with every one it applies, so one computed earlier and
  applied later is refused, and a node that finds the count changed since its
  copy was confirmed confirms it again or reports nothing. Below the cluster version that brings
  `waitingMoves`, a node of this release moves no app (`409
  FEATURE_NOT_ACTIVE`); one of an earlier release puts it in the target at
  once, as it read it before the move, and `ReleaseApp` carries no judged record.
- **A move left half done by an earlier cluster version.** Root names the source.
  The same move sent again ends it: it is judged on the source's record, and the
  app lands in place of the copy the target held.
- **A deleted organization stays deleted on root.** `DeleteOrg` drops root's
  binding and mirror base with the record, and root refuses a `MirrorTenant`
  for an organization it no longer binds: one computed before the deletion
  (a reconcile racing it) would otherwise put the record, apps and invites
  back. A `MirrorTenant` names the tenant group it was read from, and root
  refuses it unless it binds the organization to that group: an organization
  created under a deleted one's id gets a group of its own, so a mirror of the
  old one committed after it lands nowhere, though both start at mirror base
  0. An app moved to an organization root has since deleted is removed,
  not re-homed. The node stops mirroring once the binding is gone or names
  another group.
- **Root's per-app records follow the mirror.** An app deleted on its tenant is
  removed on root with root's own records of it (file bytes, delegations,
  released runs); one handed on or deleted loses its origins; one moved to
  another package loses that package's.
- **Other organizations a tenant's rules read** come with the replica
  (`RootRecord::Org`): deployment owners and the organizations releases serve,
  as root mirrors them — never the tenant's own record. A customer's tenant so
  judges whether a deployment still serves its offer.
- **The replica is read fresh**: `Node::sync_tenant` takes a root read index
  first, so a record written through another node a moment before (an offer)
  is the one judged.

Measured at `ACTIVE = true`: `deployments`, `move_app`, `deployers`,
`app_origins` and `approval_bypasses` all pass. Still open: `ImportHolder`
writing apps on root, app invites of a moved app (dropped
at the source, not carried), and the per-tenant cap of public links (the
cluster-wide `MAX_PUBLIC_LINKS` counts one tenant's apps).

**Order of work, as it landed.** (1) `SyncTenantMarks`; (2) the tenant app-group
range; (3) the root mirrors and their reconcile, with root's machinery reading
the mirror (behaviour-preserving while the cutover was off, when root was still
authoritative and the mirror was itself); (4) flip `Apps` with the org-scoped
governance commands — route, bake, route readers; (5) the two-phase `MoveApp`;
(6) `Recovery` (org-scoped commands to the tenant, account recovery on root);
(7) `Accounts`, as session groups keyed by session id rather than by
organization context ("Session groups by session id" below); then S8 (the
gate and the single-group path removed, the hard cutover declared); then S7
(each tenant group backed up beside root, a cluster founded again
keeping its invites and used proofs); last, store format 3, so a node
refuses an earlier release's data rather than serving it stranded.

### Measured with the cutover on, after the sweep fixes

Swept module by module at `ACTIVE = true`, isolated (`--test-threads 1`):
`cluster`, `component_cluster`, `consent_page`, `component_files`,
`component_packages`, `component_compute`, `deployments`, `deployers`,
`move_app`, `app_origins`, `approval_bypasses`, `access_gate`,
`org_app_teams`, `org_member_security`, `org_recovery`, `recovery`, `guests`,
`sign_up`, `upgrade_keys`, `sessions`, `refresh`, `public_links`, `lineage`,
`restore`, `key_follow_ups`, `instance_orgs`, `egress`, `org_rename`,
`tenant_shards` and `tenant_governance`, then every remaining module
(`compute_runs`, `job_nodes`, `job_runs`, `recovery_disk`,
`rollback`, `rooms`, `state_caps` and the rest) — every test passes, the ones
that failed in a sweep after their fix, **except
`upgrade_replay::a_release_data_directory_replays_to_the_answers_that_release_gave`**,
which replays an earlier release's data directory (every app on the one
system group) and finds its apps on no tenant. That is the hard cutover this
migration declares (genesis starts empty, no data migrated), not a logic gap.
S8 settled it without a migration: the hard cutover dropped the earlier
releases' replay fixtures (`crates/node/tests/fixtures/upgrade/README.md`), so
the case replays none until the next release records one, and store
format 3 refuses such a data directory at start. What the sweep fixed beyond the flip itself:
tenant groups following the system voters; a deleted organization reading as
gone and its invites redeeming nowhere; the replica carrying the accounts and
API keys a command names and syncing before prejudge; sign-up with an
organization invite redeemed on the tenant; a publisher's run spanning
organizations (`StartUpgradeRun { published }`, `NoteRunOutcome`); an outbound
approval carrying the release its approver reads; the consent page reading
invites and a deletion's count on the tenant.

## The `Accounts` flip: sessions by organization context (designed, not built; superseded by session groups by session id)

The last area, and the one the throughput goal is about: the session family
(`refresh`, `rotated_refresh`, `revoked_sessions`, `revoked_at`, `api_keys`) is
the largest write source. Under the mirror design it lands as follows.

- **Where a session lives.** A sign-in may name an organization (`org` on the
  sign-in and sign-up routes and the consent page's sign-in). A session opened
  for an organization lives on its tenant group (`CreateRefresh`, `UseRefresh`,
  `RevokeSession` route there); one opened without (today's every session, and
  an operator's) stays on root. Clients that name no organization keep working
  unchanged; the write load moves as clients adopt it. An account acting in two
  organizations holds a session per organization.
- **Routing a token.** A refresh token names its shard in its opaque body
  (`rt_<org>.<random>` for an organization session; `rt_<random>` for root), so
  `UseRefresh` routes from the token alone, with no directory write on the hot
  path. An access token (the node-signed session token) carries its session's
  organization as a claim; the gate checks revocation (`revoked_sessions`) on
  that tenant and the account-wide cut-off (`revoked_at`, written by
  `RevokeAllSessions` on root) on root, each at a read index under O2's lease —
  the two-shard read S6 names. `RevokeAllSessions` stays a single root write:
  every tenant's sessions are judged against root's cut-off.
- **Identity.** The credential a sign-in's assertion is verified against is
  root's (the account directory); the tenant's replica carries the account
  (`RootRecord::Account`, now kept in sync), so a tenant applies
  `CreateRefresh` deterministically from its log. `SetSignCount` (a passkey's
  counter) stays root's: the tenant re-verifies an assertion against the
  replicated passkey, whose counter may only lag, never run ahead.
- **API keys** stay on root: they are few, long-lived and account-wide.
- **Wire and compatibility.** The new `org` request field is additive
  (`docs/public/openapi.json`, `crates/client` regenerated, `sdks/clients`); the
  refresh token stays opaque to clients. A node of an earlier release never
  sees an organization session (hard cutover with the rest of the flip).

Order: the token format and routing (no client change); then the `org` field on
the sign-in routes and the clients; then the gate's two-shard read; then a
multi-tenant `cluster_throughput` mode to measure the win.

### Session groups by session id (built)

Chosen over organization context: shard the session family into a fixed set of
session groups (`SESSION_SHARDS`, e.g. 64, ids just below the tenant app-group
blocks), so every session leaves root with no sign-in contract or client change.
Building it surfaced one constraint that decides the key:

- **Not by account.** A refresh token is minted at `login_begin`, before the
  node knows which account will sign in (discoverable passkeys), and the sign-in
  statement the passkey signs names that token's hash. So the token cannot name
  its account's shard without changing the signed statement (a trust-boundary
  format change), and `UseRefresh` — given only the token — could not route.
- **By session id.** The session id is also drawn at `login_begin`, so the shard
  is `hash(session) mod SESSION_SHARDS` and the token names it in its opaque
  body (`rt_<shard>.<random>`): `UseRefresh`, `RevokeSession` and
  `RefreshReused` route from the token or the access token's `session` claim
  alone. A session root admitted (sign-up, account recovery) is put into its
  group by a node-written `PutSession` carrying the record the request made;
  root keeps no copy of it.
- **Account-wide revocation reaches every session group.** One account's sessions
  spread over the groups, so `RevokeAllSessions` (root), a finished account recovery
  and a passkey's removal write one `RevokeShardSessions` per session group, all at
  once (`Node::revoke_sessions_everywhere`). The request is answered as done only
  once every group took it: a group that does not commit in time answers `503`, and
  the groups left are tried again in the background (`REVOKE_RETRY_FOR`); an entry
  revokes only sessions opened by its time, so a retry never ends a later sign-in.
  (A per-account cut-off on root, checked by the gate and `UseRefresh`, was the first
  plan; it would make the revocation one write, at the cost of a new account field
  replicated to every session group.) Regression:
  `refresh::sign_out_everywhere_is_not_answered_while_a_session_group_has_not_taken_it`
  (`200` with the sessions of a held group still live before).
- **Hosting and identity** reuse the tenant machinery: every system voter hosts
  every session group, which follows the system voters; a session group's
  replica carries the accounts its commands name (credentials for the sign-in
  assertion) and root's marks (`session_proofs_from`), through the same
  `SyncTenantRoot`/`SyncTenantMarks` path narrowed to accounts.
- **A sign-in's account half** (the passkey's last sign-in, the activity
  entry) goes to root in a node-written `NoteSignIn` after `CreateRefresh`
  applied on the session group, so root's account record and activity stay
  whole. A session whose passkey root no longer holds is refused at refresh,
  judged on root's directory, and a passkey's removal revokes the sessions it
  opened in every session group ("Sessions across the groups" below).

**What landed.** `shard::SESSION_SHARDS` (4; 16 at first, cut to 4 because each group's read-index round is shared only by its own requests) session groups at the top of the
tenant id range, voted on by the system voters and following them, and held by
every other member of the system group as a learner (so no node reads a session
from root's copy). Each is founded with the voters root's first `FoundGroup`
for it records, preferably by the voter at `group % voters`, which becomes its
first leader, so the session load spreads from the start (by any of them once
it has waited `founding_grace` unformed; "Membership of the system-family
groups" below); leadership is not moved back after an election or a stopping
node puts it elsewhere; a group the founding
voter could not initialize yet (voters not all known at start) is initialized on a
later reconcile. Refresh tokens of a sharded session are `rt_s<shard>.<random>`
(`shard::refresh_prefix`, opaque to clients); `UseRefresh`, `CreateRefresh`,
`RevokeSession`, `RefreshReused` (now carrying its session) and `PutSession`
route to the session's group (`SystemCmd::session_group`, `shard_in`); a
session group's read index (`internal/session/index`, leased as root's) backs
the gate's revocation check and the refresh path; `RevokeAllSessions` fans out
as `RevokeShardSessions` to every group; a session group's replica carries root's
marks and the accounts its commands name, synced before prejudge. Measured at
`ACTIVE = true`: `sessions`, `refresh`, `sign_up`, `recovery`, `org_recovery`,
`account_proofs`, `activity`, `approval_bypasses`, `access_gate` and
`tenant_shards` pass; `consent_page`, `deployments`, `move_app`,
`org_app_teams`, `guests`, `upgrade_keys`, `component_cluster` and `cluster`
(211 tests, with the fixes below) pass with sessions sharded.

**Membership of the system-family groups.** Tenant and session groups follow
the system voters; while they converge:

- A group is initialized once, by its founding voter (`group % voters`, so the
  groups' first leaders spread over the voters), and root records it once a member applied an
  entry of its first leader, so most voters have it and it outlives its founder
  (`MarkGroupsFormed`, `SystemState::formed_groups`); a node that starts hosting
  a group root records is never its founder, so a new voter hosting a group
  before its members added it cannot found a second, empty group under the same
  id (the split brain the rolling-replacement test exposed). A group the first
  voter could not initialize yet is retried on a later reconcile. The membership it is
  founded with is root's first `FoundGroup` for it (`SystemState::founding`), so every
  founder uses the same voters; a tenant group's founder that has not written it within
  `FOUNDER_HEAD_START` (500 ms: it is down, or behind on root) is replaced by the first other
  voter to write it with itself first; a group still unformed after `founding_grace` (four
  longest election timeouts: its founder is down) is founded by any of them,
  and openraft takes one membership initialized on several nodes as one group. The
  `MarkGroupsFormed` write is made again on every pass until it lands, and the group's voters
  do not change before it. Regressions: `cluster::founding::*` and, in
  `cluster::system_group`:
  `a_new_organization_is_usable_while_the_voter_that_would_found_its_group_is_down`
  (the organization's writes `503`ed until the founder came back, before),
  `a_new_organization_answers_at_once_while_its_founder_is_behind`,
  `a_group_is_founded_by_another_voter_when_its_recorded_founder_does_not` and
  `session_groups_spread_their_leaders_when_the_other_founders_are_late`.
- A node that leads such a group keeps tending it even after it left the system
  voters, so it hands the group on before it goes.
- `DELETE /ops/nodes/{id}` answers `503` (retry) while a hosted tenant or session
  group's voters are not yet the system voters, so removing nodes one after
  another never leaves a group without its quorum.

- The check runs on the system leader, a system voter, which hosts every tenant
  and session group: one it does not host yet, or hosts without having joined
  it, counts as lagging too. Checking only the groups it already hosted let a
  rolling replacement remove two founders while a session group the new leader
  had not joined still sat on them, and that group lost its quorum for good.
- The reconcile tends every hosted tenant and session group at once (each
  group's new members join as learners together), so a replacement converges in
  about one learner catch-up rather than one per group:
  `cluster::cluster_version::nodes_on_the_next_release_keep_the_data_of_the_ones_before`, which
  removes the three founders back to back, passes.
- A command for a session group a system voter does not host yet (a cluster
  just started, before the reconcile opened it) opens the group first
  (`Node::host_session_now`) rather than falling back to root, which refuses it.
- A session root admitted (sign-up, account recovery) is put into its group
  from the record the request made (`Node::put_session`), not from root's
  replica, which keeps no copy; a command judged on a session group this node's
  replica has not caught up on (a `PutSession` made through its leader) is
  judged again once it has.

Placement that moves the groups ahead of a removal (the design's "Membership and
placement") is still not built; the gate makes removal wait instead. The
multi-node fault suite is where convergence must be proven before the flip.

**Sessions across the groups.** A passkey removal revokes the sessions that
passkey opened in every session group (`RevokeShardSessions` with the passkey),
as account recovery revokes all of them; the organization and deployment
reports (`session_use`) and the session list read the sessions of every group
this node hosts, merged with root's and counted once by session id.

### Throughput, measured

`cargo bench -p calimero-node --bench cluster_throughput -- --secs 15` (three
nodes in one process, merod's Raft timing, no added peer latency), the session
rows, cutover off against on, measured with 16 session groups (4 now). Its `session group entries/s` column counts the
session groups' entries, summed:

| row (64 sessions) | lease | off: refreshes/s | on: refreshes/s | off: root entries/s | on: root / session entries/s |
|---|---|---|---|---|---|
| every refresh exchanged | 0 | 883 | 973–1098 | 881 | 0 / 973–1098 |
| young tokens kept | 0 | 8983 | 3583 | 0 | 0 / 0 |
| every refresh exchanged | 50 ms | 850 | 1166 | 853 | 0 / 1165 |
| young tokens kept | 50 ms | 15001 | 12875 | 0 | 0 / 0 |

- **Writes leave root.** With the cutover on, an exchanged refresh writes
  nothing to the root log (881 entries/s before, 0 after); the session groups
  take them, with leadership spread over the voters. Refreshes per second rise
  10–37 % and p99 falls (153 → 101–121 ms at lease 0). The app rows do not move:
  they never touched the system group.
- **Kept refreshes cost more read-index rounds.** A kept token needs a fresh
  state of root (its passkey) and of its session group (its record). With the
  cutover off, the 64 concurrent callers share one root round (`ReadRounds`);
  with it on, they spread over 16 groups, so each group's round serves about
  four callers. At the default lease (0) that costs 60 % (8983 → 3583/s). It was
  worse before two fixes made here: the refresh made root's round twice and the
  group's round after it, one after another (3116/s), and the session groups'
  rounds were not shared at all (3413/s with the rounds made once and
  together). Now the two rounds run concurrently, each once, and session
  groups share rounds as root does (`ReadRounds::round`, one per shard).
  With a read lease the gap mostly closes (15001 → 12875/s at 50 ms).
- **A read lease errs on exchanges, cutover or not.** At a 50 ms lease the
  exchanged row reports errors in both modes (270 off, 201 on): a refresh made
  right after the previous one on another node can take a leased index from
  before that exchange and call the new token unknown. This predates sharding.
  It must be fixed before a non-zero lease is used for refreshes.
- **What would close the kept gap at lease 0:** fewer session groups (rounds
  scale with groups, not sessions), or one read-index round over every group a
  node leads. The first is built: `SESSION_SHARDS` is 4, at which a kept
  refresh ran at 6,319/s against 4,330/s at 16 (its rustdoc). The second is
  built in part: a follower asks a leader about every group it leads in one
  request (`internal/read-index`, `Node::leader_index`), and a leader shares
  one confirmation among the peers asking (`led_read_index`). Each group's
  leader still confirms that group with its own heartbeat round. Kept
  refreshes went from 5,653–6,106/s to 7,612–7,783/s on a 4-vCPU container
  ([Testing](../src/content/docs/contribute/testing.mdx), "Read-index
  requests per leader"). The bench runs all three nodes on one machine, so the groups' heartbeats
  share its CPU. Separate machines need the
  multi-node measurement before the flip.

### At scale: many organizations and people (`scale_load`)

`cargo bench -p calimero-node --bench scale_load` (added in [calimero-network/core#5584](https://github.com/calimero-network/core/pull/5584)) makes `--orgs`
organizations, each with an owner, its own kv app and an invite. `--users`
people then sign up with those invites, all at once, 64 in flight. Each person
then waits about two seconds (jittered) and acts: a write or a read on their
organization's app, now and then a session refresh. The bench reports:

- the sign-up rush and the load's rate, latency and errors;
- the root and session log rates;
- the root snapshot, measured and projected to `--project-users` by copying
  each person's records under new ids.

`--urls` points the same load at a real cluster. Runs on a 4-core, 15 GB
machine, three nodes in one process, 100 organizations, 30 s of load, before
root stopped keeping a sign-up's session and before the mirror and sync cuts
below (not measured again here):

| people | cutover | sign-ups/s (errors) | actions/s of offered | write p50 / p99 | read p99 |
|---|---|---|---|---|---|
| 1,000 | off | 477 (0) | 496 / 500 | 5 / 21 ms | 16 ms |
| 1,000 | on | 195 (0) | 495 / 500 | 5 / 376 ms | 28 ms |
| 3,000 | off | 336 (115) | 1054 / 1442 | 761 / 2879 ms | 1489 ms |
| 3,000 | on | 156 (0) | 1030 / 1500 | 893 / 3215 ms | 3676 ms |
| 6,000 | off | 65 (1193) | 32 / 2404 | 10.7 / 18.7 s | 10.2 s |
| 6,000 | on | 169 (1191) | 50 / 2404 | 8.2 / 20.5 s | 17.3 s |

Root snapshot projected to 100,000 people (one session each), either mode:
about **100 MB** of JSON, written in about 270 ms and read in about 420 ms, and
about **570 MB** of memory for each in-memory copy of the state.

What it shows:

- **One machine tops out near 1,000 actions/s, and it collapses past it.**
  Three nodes and every simulated client share 4 cores. Twice the offered load
  past the knee does not hold the rate; it drops to 30–50 actions/s with
  10–20 s latency. Nothing sheds load or pushes back, so an overloaded node
  falls over instead of saturating. This must be measured on separate
  machines before any capacity is promised. If it holds there, the API needs
  admission control (refuse early with `503`, which clients retry) rather than
  queueing without bound.
- **The cutover buys nothing here, and costs sign-ups.** At every size the
  action rate is the same within noise. Sign-ups are 2.4× slower with it on:
  as measured, a sign-up wrote root, then put the session into its group, then
  noted the sign-in back on root. Now it writes root once (`CreateAccount`,
  which records the sign-in) and its session group once (`PutSession`). The
  write p99 is worse at 1,000 people (376 against 21 ms). The app work, on the app groups, is what loads the nodes, and the
  control plane is far from its limit at these sizes.
- **Root kept every sign-up's session with the cutover on, as measured.**
  `PutSession` copied a session root opened into its group but left root's
  copy, which stayed until it expired (30 days), so root's snapshot was as
  large with the cutover as without (about 100 MB per 100,000 people). Root now
  keeps no copy: `CreateAccount` and `FinishAccountRecovery` carry the session's
  record only for the node to put into its group. The projection has not been
  measured again since.
- **New connections are capped per node.** The sealed transport answers at most
  100 new client sessions per second per node, with a burst of 200
  (`HANDSHAKES_PER_SECOND`, `HANDSHAKE_BURST` in `calimero-sealed`). A sign-up
  rush past that gets `503 busy`, and `calimero-client` does not retry it.
  Three nodes open about 300 per second: 100,000 people arriving within 15
  minutes is 111 per second (fine), within 5 minutes 333 (refused in part).

- **Sign-ups are rate-limited per node.** merod takes 30 sign-ups per node per
  minute by default (`api::SIGN_UPS_PER_MINUTE`, `--sign-ups-per-minute`), and
  refuses the rest `429 RATE_LIMITED`. The in-process harness sets no such
  limit; `--urls` against `merod local` showed it (117 of 200 sign-ups refused).
  At the default, three nodes onboard about 5,400 new accounts an hour, so
  100,000 takes about 18 hours unless the operator raises it. Signing in again
  is not limited by it.

**Organization writes (measured later, `scale_load --org-write-secs`).** 100
organizations' owners each setting their organization's metadata back to back,
all at once, 1,000 people signed up, same machine:

| | single group (rc.39's path, commit `60a0864`) | sharded |
|---|---|---|
| organization writes/s | 1,814 | 741 |
| p50 / p99 | 49 / 120 ms | 135 / 201 ms |
| root log entries/s | 1,814 | 1,072 |
| sign-ups/s (organization invites) | 346 | 316 |

Sharding made organization writes 2.4× slower here, for two reasons. At the
time every tenant write was mirrored to root (`MirrorTenant`) before it
answered, metadata included, so root still took about 1.4 entries per
organization write and each write paid two consensus rounds (the cuts below
end that for writes root does not read). And every tenant group lives on the same three system voters,
so splitting the log adds per-group cost without adding machines: sharding can
only pay once tenant groups are placed on other nodes than the system voters
(the design's "Membership and placement", not built), and once root stops taking
a write for each tenant write (a mirror of only what root reads; the cuts below
did this, though the mirror is still written before the write answers, not in
the background).

**After the mirror and sync cuts.** Root's mirror of an organization stands its
metadata in as a same-size placeholder (`tenant_sync::root_view`: other tenants
read only its size, for the per-account bound), so a metadata write costs its
tenant one entry and root none. Every node holds every tenant group (a node
that does not vote, as a learner), so no node reads an organization from root's
copy. A write syncs its tenant's replica of root once (when judged, not again
when proposed), and a node skips the scan of root's registries when it found
them matching at root's current index (`Node::registries_checked`). Same run,
three times:

| | single group | sharded, before | sharded, now |
|---|---|---|---|
| organization writes/s | 1,814 | 741 | 1,215, 1,246, 911 (±15 % run to run) |
| root log entries/s during them | 1,814 | 1,072 | 27 to 33 |
| sign-ups/s (organization invites) | 346 | 316 | 240 to 264, no errors |

Root is now nearly untouched by organization writes. On one 4-core machine the
sharded rate stays below the single group's: a hundred tenant groups on the same
three voters share the same cores, and each write still pays a read-index round
on root (`sync_tenant`'s `fresh`) beside its own. Placement beyond the system
voters is what turns the spread into more machines, and that can only be
measured on separate nodes.

Verdict at the time measured, for the target of 100,000 people per cluster:
the cutover was **not** worth switching on. It did not raise capacity on these
measurements and it slowed sign-ups. The limits found were app work per node
(with a collapse past saturation), the per-node handshake cap, and the root
snapshot's size, which the cutover as then built did not shrink. The two
preconditions named then have landed: root keeps no copy of the sessions it
hands to groups, and a sign-up writes root once. The cutover shipped
in 1.0.0-rc.40. Before any capacity is promised: a run on separate machines
with `--urls`.

## S7 under the mirror design: snapshots, backup, recovery

**As shipped (1.0.0-rc.40; sessions left out from 1.0.0-rc.50 on).** The system
backup is root's state. The session groups are not backed up, and a cluster
founded again (`Node::refound`) starts with no session: `system::refound` drops
those root holds, and forgets which
groups the old fleet formed (`formed_groups`), so the new fleet forms its tenant
and session groups afresh and seeds each tenant from root's mirror. The recovery
disk's system file holds root's state without the sessions
(`Node::sys_without_sessions`). Releases before 1.0.0-rc.50 backed each session
group up (`backup::session_subject`, `session-<k>`) and folded the sessions into
root's state when they founded a cluster again. In such a cluster, a session root
holds but its group does not moves
into its group on its first refresh (`MoveSession`); one root holds revoked stays
refused, and the gate checks root's revocations as well as the group's. A
refresh token exchanged before the backup and presented again afterwards ends
its session in the group (`RevokeSession`), as before the backup; the token
itself stays out of the group, which keeps only so many exchanged tokens of a
session. A session holds a token for each app it opened, and one entry moves all
of them. The log decides it: the entry changes nothing where the group holds
anything of the session (a live token, an exchanged one or its end), and the
refresh goes on with what the group says, so a move that is late, sent twice or
raced by another app's brings nothing back. Root keeps its copy of a session
that moved, and the copy counts, for a refresh, the session list and the usage
report, only while the group holds nothing of the session. So that this stays
true for as long as root's copy lasts, the move leaves a mark in the group: an
exchanged token no exchange pushes out (`moved_mark`), which outlasts the copy
by `REVOKED_SESSION_KEEP_SECS`, more than two nodes' clocks differ. Without it a
group could forget a session's end and every token it exchanged first. A session
that ends before it moved gets the same mark (`PutSession { exchanged }`,
`Node::note_session_moved`), which goes in before the end, because a group takes
nothing of an ended session. A move needs cluster version 1.0.14
(`Feature::SessionMoves`): below it the refresh answers `503`. A node
reads root's copy only once its replicas of root and of the group caught up, and
answers `503` otherwise, also while it has not opened the group. An exchange the
log refuses is judged again on the group's latest state: a token still live there
gets that refusal, and one that no longer is ends its session by name. An exchange
sent again because its answer was lost is refused as made already
(`REFRESH_EXCHANGED`), and the refresh goes on with the token it made. A node that
cannot catch up asks the log, and answers `503` where the log does not decide. Each tenant group is backed up
too (`backup::tenant_subject`); the founder puts back what root's mirror does
not hold: the organization's metadata, in the state it seeds the tenant from, and its
pending invites and used proofs before the tenant is seeded (`RestoreTenant`). Regressions:
`restore::a_cluster_founded_again_keeps_invites_and_ends_every_session`,
`restore::an_organization_takes_changes_once_its_state_is_back`.

The `Apps` flip changes what S7 needs. **No snapshot format change**: a tenant
group snapshots and restores as any group does (`calimero-log`'s in-memory
checkpoint per group), and its machine's role is not in the snapshot — the node
builds a tenant machine with its role from root's `tenant_groups` when it hosts
the group (`Node::ensure_tenant_group`), so `SNAPSHOT_FORMAT` stays (2). The
store format did change: format 3 (`calimero_log::STORE_FORMAT`) is the sharded
store, with root, each tenant group and the session groups holding their own
rows, and a node refuses a store in any earlier format rather than serve
organizations no tenant group holds (a hard cutover, no reader for format 2).
`merod inspect` already lists every group in the store, tenant groups included.

**Backups and the recovery disk read root, which mirrors every tenant.** The
system backup (a snapshot of group 1) and the recovery disk's `system` and
`holder` files are root's state, and root holds `MirrorTenant`'s copy of every
organization's record and apps. A cluster founded again from them re-forms each
tenant group and seeds it from root (`SeedTenant` carries the organization,
its members' accounts and its apps), so an organization and its apps come back
whole. What a tenant holds that root does not mirror, the organization's
**invites** and the **proofs the tenant marked used**, comes back from the
tenant group's own backup (`RestoreTenant`, "As shipped" above). One gap
remains: root mirrors an organization's own metadata only as a same-size
placeholder (`tenant_sync::root_view`), and neither the seed nor
`RestoreTenant` carries the real value, so an organization's metadata does not
come back from such a restore; it is open.

## Open questions / risks

- **The gating decision: verifying a credential inside a tenant** (decided:
  the tenant verifies consent against the passkeys its own log holds, from
  `SeedTenant`, the entry that registers a joining member and the replica of
  root's accounts, `RootRecord::Account`, trusted at the attestation boundary;
  "Progress with the cutover on" above). As first posed: a tenant command's authority is a consent proof
  (`proof::verify_consent`) checked against the actor's **credentials**, which
  live in the **root** account directory (one account acts across many orgs). A
  tenant group hosting the command's `apply` does not hold that directory. Baking
  the credential into the entry at propose is not enough on its own: `apply` must
  judge authority on every node from the log alone (invariant: *a node that only
  sees the log cannot forge a decision*), so a faulty or compromised leader that
  baked a forged credential-plus-consent pair would be believed. The flip needs a
  way for a tenant to verify, from the entry alone, that a credential is bound to
  its account — e.g. a **signed credential binding** (operator- or cluster-key
  signed when the credential is registered on root, verifiable by any shard)
  carried in the entry. This is a genuine security-design choice for the
  attestation/identity model and must be decided before any tenant applies a
  consent-bearing command; it is deliberately not improvised. Account-level
  sessions and `SetOrgMetadata` (no consent proof) do not hit it, but the hot
  org/app/session commands do.
- **Root read freshness vs. a tenant write's latency.** Each tenant write now
  takes one root read-index round before it is judged (`Node::sync_tenant`),
  measured in "At scale". As first posed: reading the fleet quota
  from the root group on every `CreateApp` reintroduces a cross-group round;
  caching it needs a staleness bound the quota semantics accept. Quantify before
  committing to synchronous root reads.
- **Account identity placement** (decided: the directory lives on root, and a
  tenant or session group replicates the accounts its commands name). Whether
  the account-existence index lives in the root group or is replicated per
  tenant changes the sign-in path; both satisfy invariant 3 but with different
  latency.
- **Rebalancing.** Organizations are created and deleted continuously; a
  tenant-shard-per-org fleet needs the placement and move machinery to retire and
  relocate shards, not only create them.
- **Blast radius of the cutover.** The split touches the most central log in the
  system. It shipped as a hard cutover instead of a migration (genesis starts
  empty, store format 3 refuses an earlier store, `.github/upgrade-from` names
  it), so the shadow-build-and-verify step and the digest check against the
  source were not built; the multi-node validation on separate machines is
  still open.

This is the highest-risk item in the performance design and the last
non-sharding ceiling; it is deliberately design-led, and this note plus the seam
are its starting point, not a landable migration.
