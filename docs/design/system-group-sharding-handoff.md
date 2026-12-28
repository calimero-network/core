# Handoff: finishing system-group tenant sharding (S5 remainder → S7 → S8)

This is an implementer's handoff for the work that remains after PR #5559 (the
`Orgs`-area flip, gated off). Read it with the design note
([`system-group-sharding.md`](./system-group-sharding.md)) — that note is the
*why*; this is the *what next, in what order, and the traps*. Everything here is
grounded in the code as it stood on that PR branch; §1 says what the code
is now.

## 1. Where things stand (read this first)

The work this handoff planned has landed for 1.0.0-rc.40, a hard
cutover; §2 onward keep the plan as it was written, so they still speak of
`shard::ACTIVE`, `shard::owns` and `flipped()` holding `Orgs` alone. What the
code is now:

- **No switch.** `shard::ACTIVE` and the single-group path are gone: every
  cluster runs root (`SYSTEM_GROUP` = 1), a tenant group per organization and
  `shard::SESSION_SHARDS` (4) session groups. `shard::flipped` returns true for
  `Orgs`, `Apps` and `Updates`; the organization-scoped `Approvals` and
  `Recovery` commands route to the tenant by command (`SystemCmd::on_tenant`).
  `apply` checks its machine's role against the shard the command routes to
  (`SystemCmd::shard_in`).
- **The order of slices, as landed:** (1) the `Orgs` flip with the routing
  layer, tenant-group lifecycle and `SeedTenant`, gated off; (2) the governance
  standings for root-applied commands (design note, "The governance areas stay
  on root"); (3) `SyncTenantMarks`, the tenant app-group blocks, root's mirror
  of each tenant (`MirrorTenant`) and each tenant's replica of root's
  registries (`SyncTenantRoot`); (4) the flip of `Apps`, `Updates` and the
  organization-scoped `Approvals`/`Recovery` commands, then the two-phase
  `MoveApp`; (5) `Accounts` as session groups keyed by session id, not by
  organization context (design note, "Session groups by session id"); (6) S8:
  the gate and the single-group path removed, the hard cutover declared
  (`.github/upgrade-from`); (7) S7: each tenant and session group backed up
  beside root, a cluster founded again keeping its sessions, invites and used
  proofs; (8) store format 3 (`calimero_log::STORE_FORMAT`), so a node refuses
  an earlier release's data directory, and a refound refuses an unsharded
  system backup (`node::restore::refuse_unsharded`).
- **Founding.** A tenant or session group is founded with the voters root's
  first `FoundGroup` for it records, preferably by the voter at
  `group % voters`, by another once it missed `FOUNDER_HEAD_START` (a tenant group) or
  `founding_grace`;
  root records it formed (`MarkGroupsFormed`) and it is never founded again.
- **Mirroring.** After a tenant write the node writes `MirrorTenant` to root
  only when root's view differs (`tenant_sync::mirror_diff`); an
  organization's metadata is mirrored as a same-size placeholder
  (`tenant_sync::root_view`), so a metadata write costs root nothing.
- **Sessions and invites.** Root keeps no copy of a session it hands to its
  group (`PutSession`); an account-wide revocation writes `RevokeShardSessions`
  to every session group and answers `503` until every group took it. A
  sign-up through an organization invite spends a use on the tenant first, and
  root admits the account only once its mirror holds the member
  (`accounts::reserved_org`, `Node::await_mirrored_member`).
- **Open** (design note, status and "Open questions"): a multi-node validation
  on separate machines, and placing tenant and session groups beyond the
  system voters.

**The remaining flips were not mechanical** (as written before them).
`shard::area_placement` marks
`Apps`/`Accounts`/`Recovery` as `Tenant`, but the S2 field partition (design
note, "Field classification") keeps the **account identity directory**
(`accounts`, `credentials`, `recovery_keys`, `account_recoveries`, `backup_keys`,
`activity`) on **root**, because an account is cluster-wide. So an area whose
commands write account-following state cannot simply be added to `flipped()` —
its machine would not own the state it writes. Resolving that split **is** the
work; see §4.

## 2. The toolkit (mechanisms an implementer uses)

All in `crates/node/src/`.

- **`system/shard.rs`** — `ShardId` (`Root` | `Tenant(OrgId)`), `Scope`
  (`Cluster` | `Org` | `OfApp` | `OfAccount`), `area_placement(Area)`,
  `flipped(Area)` (the per-area switch — **add an area here to flip it**),
  `shard_for(active, tenant)`, `owns(role, tenant, active)` (apply-side mirror),
  `tenant_of(scope, resolve_org)`, `TENANT_GROUP_BASE` (`1<<32`), `ACTIVE`.
- **`SystemCmd::scope()`** (`system.rs`) — exhaustive classifier mirroring
  `SystemCmd::area`. For `OfApp`/`OfAccount` the owning org is read from the root
  directory at propose time. **A new command must be classified here.**
- **Role-aware apply** — `shard::owns(role, tenant, active)` guards that a
  command is applied by exactly the shard its write routed to. A command on the
  wrong role is a routing bug, not a no-op.
- **Resolve-at-propose (baking)** — a command that reads another shard's state
  bakes those facts into the entry at propose, so `apply` reads only its own
  shard (the determinism rule, `crates/node/CLAUDE.md` rule 1). Examples already
  in the tree: `CreateApp`/`TransferApp`/`SetAccess`/`SetAppMetadata` bake
  `org: Option<Box<Org>>`; `OfferApp` bakes `serving: Vec<Org>`; `RedeemInvite`
  bakes `org`/`redeemer`. Owner-membership facts bake as boolean flags
  (`owner_in_org`, `owner_in_team`, `in_deployment`, …).
- **The cross-shard read convention** (documented at the hub method in
  `system.rs`, above `member_of`): a **plain** method reads this shard's own
  state; a **`_with`** twin takes an `extra: &BTreeMap<OrgId, Org>` of orgs
  resolved from their tenant shards (multi-org reads); an **`_at`** twin takes a
  single `Option<&Org>`; a **`Node` `*_fresh`/`*_view` helper** (`node.rs`) fans
  the orgs out and fills the map before proposing or answering. Gates on a
  sharded read go through the `Node` helper; local reads call the plain method.
- **`SeedTenant`** (`system/orgs.rs`) — once a tenant group forms, the leader
  seeds it with the org record and a projection of its members' passkeys, so the
  tenant verifies consent **from its own log alone** (`Proofs::consent_of`).
  This is the identity keystone that lets a tenant apply a consent-bearing
  command deterministically without trusting a peer. Any new tenant-applied
  command that checks a consent proof depends on the needed credential being in
  the tenant's seed (see §4, the credential-binding decision).
- **`Node` helpers** (`node.rs`): `sys_with_org(org, f)` hands a gate the root
  state + the org from its tenant together; `org_of(org)` fetches one org from
  its shard; `sys_org(org, f)` reads an org's own-data shard; `system_shard`
  resolves a `Tenant(org)` to the hosted group; `ensure_tenant_group` + the
  reconcile loop (around `node.rs:3000`) form/host/seed tenant groups;
  `release_org_view`/`deployment_serve_view`/`*_fresh` build the `extra` maps.

## 3. The recipe to flip one area (from the `Orgs` flip)

For each area X you flip (add `Area::X` to `flipped()`):

1. **Confirm the state is tenant-owned.** Every field the area's commands write
   must be a tenant-owned field (S2 table). If any is root (account-following),
   stop — resolve the split first (§4).
2. **Scope every command.** `SystemCmd::scope()` must return the owning org for
   each of the area's variants. Commands that name only an app/account resolve
   through `tenant_of`'s `OfApp`/`OfAccount` lookup; token-keyed commands that
   name no org need a root directory (as invites got `invite_org`/`BindInvite`).
3. **Bake cross-shard reads.** For each thing the area's `apply` reads that lives
   on another shard, add a baked field to the command and read it at propose
   (the resolve-at-propose pattern). Apply judges the baked value.
4. **Route every reader.** Every gate/API/consent-page path that reads the area's
   state must read it from the owning shard (`sys_with_org`/`org_of`/`sys_org`,
   or a `_with`/`_fresh` fan-out for multi-org reads).
5. **Validate at `ACTIVE=true`** (see §6): the area's `it` tests must pass with
   the cutover flipped on, run isolated.

The `Orgs` flip touched ~128 org reads across ~20 files; expect each area to be a
comparable, self-contained pass.

## 4. The central unresolved design problem: identity on root, scope on tenant

This blocks `Accounts` and `Recovery` and is the real research the design note
flags. **Decide and document it before implementing either.**

- **An account is cluster-wide.** `accounts`, `credentials`, `recovery_keys`,
  `account_recoveries`, `backup_keys`, `activity` stay on **root** so one account
  can act in many orgs. A tenant command whose authority is a consent proof must
  verify it against the actor's credential — which is on root, not the tenant.
- **The resolution the note assumes (fork Y, attestation-level):** project the
  credential a tenant needs into its seed (`SeedTenant` already projects member
  passkeys), kept in sync on credential/membership change, so the tenant verifies
  from its log. The open risk (design note, "Open questions") is a faulty or
  compromised leader baking a forged credential; the note's answer is the
  attestation boundary the fleet already trusts (the leader is attested; consent
  is re-verified from the baked passkey). **If you want a stronger guarantee,
  add a signed credential binding** (operator- or cluster-key signed at
  registration, verifiable by any shard) carried in the entry. Pick one and
  write it into the design note before flipping.

### `Recovery` (`system/recovery.rs`, `Area::Recovery`)
Commands: `SetAccountRecoveryKey`, `RemoveAccountRecoveryKey`,
`StartAccountRecovery`, `CancelAccountRecovery`, `FinishAccountRecovery`,
`SetBackupKey`, `ImportHolder`, plus the org-scoped `SetRecoveryKey`/
`StartRecovery`/`CancelRecovery`. **Split required:** the `*AccountRecovery*` and
`backup_key`/`ImportHolder` commands touch root account state → keep on root; the
org-scoped recovery commands → tenant. This likely means `Recovery` does **not**
go into `flipped()` wholesale; instead route by command (as the `Scoped` areas
do, below), or split the area. Decide which.

### `Accounts` (`system/accounts.rs`, `Area::Accounts`) — the hardest, biggest payoff
Sessions/refreshes/API keys are the largest write source — the whole point of
sharding. Design note "The crux: identity is root, sessions are tenant": a
session shards by the **org context it is minted for**; account-level sessions
(no org) stay on root. Work:
- Give the sign-in contract an org the token names; a principal acting in several
  orgs holds a session per org.
- Move `refresh`, `rotated_refresh`, `revoked_sessions`, `revoked_at`,
  `api_keys` to the tenant (by org context); keep `accounts`/`credentials` on
  root.
- **The access gate (S6) becomes a two-shard read**: account identity from root,
  the session/membership from the acting org's tenant, each at a read index under
  O2's lease (`Config::sys_read_lease`). `api::gate`/`principal` must carry the
  request's org context.
This is a subsystem change; do it last among the flips and on its own.

### `Apps`, `Updates` and the org-scoped governance commands — flipped
They moved together (design note, "The `Apps` flip: tenants authoritative, root
mirrors"): a tenant is authoritative for its organization's whole record, its
apps and their invites; root keeps mirrors (`MirrorTenant`) for its own
machinery, and each tenant a replica of root's registries (`SyncTenantRoot`).
`Deployments` stay on root (cross-organization by nature) with the actors'
standings baked in; the operator's approvals stay on root. The open items are
listed in the design note under "What landed".

**Where it stands:** `Orgs`, `Apps`, `Updates` and the org-scoped
`Approvals`/`Recovery` commands are on tenants, with root mirroring them and
each tenant replicating root's registries; the swept modules pass with the
cutover on (design note, "Measured with the cutover on, after the sweep
fixes"). Left: `Accounts` (designed in the design note, "The `Accounts`
flip"), the S8 cutover itself (flip `ACTIVE` on, delete the single-group path,
declare the hard cutover), and the real multi-node validation before it.

## 5. Pitfalls this session hit (save yourself the round-trips)

- **Determinism (CLAUDE.md rule 1).** `apply` reads only the entry, its own
  shard's state, and the logged cluster version — never another shard. Any
  cross-shard fact must be baked. A `_with`/`_fresh` fan-out is for
  propose/gate/read time, **never** inside `apply`.
- **`check-no-user-data-at-info.py`** (a trust-boundary CI gate, not in clippy):
  no `info!`/`warn!`/`error!` may log an error's words or user text. Route errors
  through `crate::log_safe::kind(e.as_ref())` / `log_safe::serde(&e)` and log
  `error_kind = %…`. Org ids are fine; error text and names are not.
- **Rustdoc intra-doc links** (`Rust docs` CI job, `-D warnings`, **no**
  `--document-private-items`): a public doc may not link a `pub(crate)`/private
  item. Make links to `shard::ACTIVE`, `shard::TENANT_GROUP_BASE`,
  `Node::system_shard`, etc. plain code spans, not `[` `]` links. Verify with
  `RUSTDOCFLAGS="-D warnings" cargo doc -p calimero-node --no-deps` (do **not**
  add `--document-private-items`; it hides the error).
- **Trust boundary PR block.** Any PR touching `TRUST_BOUNDARY_PATHS`
  (`scripts/check-trust-boundary.py`) must carry the template's Trust boundary
  checklist in its body, every line ticked, or the `Trust boundary` job fails.
- **Merging `master`.** `master` has refactored the org-authority helpers into
  `check_delete`/`check_access`/`check_app_metadata`/`prejudge` and added
  `hidden_from`/`origin_admits`, and changed the arity of `manages_app`/
  `may_reach`/`owner_acts_as_logged`/`is_org_admin`/`may_set_access`/
  `check_grants`. When you merge, **keep the sharding's org threading** (don't let
  master's internal-read refactor silently revert the cross-shard routing) and
  reconcile the helper signatures.
- **Disk.** The `it` test binary is ~1.7 GB; a dev box with a small write
  allowance can't link it. Keep `target/debug/incremental`, `build`, `doc` and
  stale `deps/it-*.tmp*` pruned. CI has the headroom; lean on it for the full
  suite.

## 6. Validation

- **Fast, local:** `cargo build -p calimero-node`,
  `cargo clippy -p calimero-node --all-targets -- -D warnings`,
  `cargo fmt -p calimero-node -- --check`, `python3 scripts/check-code-refs.py`,
  `python3 scripts/check-no-user-data-at-info.py`,
  `RUSTDOCFLAGS="-D warnings" cargo doc -p calimero-node --no-deps`.
- **The flip itself only shows at `ACTIVE=true`.** CI runs `ACTIVE=false`, so it
  does **not** validate a flip. To validate: set `shard::ACTIVE = true`, build
  the `it` binary, run the area's tests isolated (`--test-threads 1` — the
  per-org tenant groups make 4-way parallelism tip timing-bounded tests on load),
  confirm green, then **reset `ACTIVE=false` before committing**. The whole suite
  passed isolated at `ACTIVE=true` for the `Orgs` slice this way.
- **Real apps e2e** (strong, fits a constrained box): build `merod`+`meroctl`
  from the branch, `cd` the `calimero-network/apps` repo, set
  `MEROD_BIN=…/target/debug/merod` and `meroctl` on `PATH`, `export
  CARGO_TARGET_DIR` to a shared dir, then `pnpm merod-local e2e <app>` per app
  (kv-store, conformance, scaffolding-e2e, mero-calendar, mero-chat, mero-docs,
  mero-vote all passed on the `Orgs` slice). This exercises org-scoped access,
  members and private-release visibility against the branch's node.
- **The real gate (not available in a dev sandbox):** failover, cross-zone
  placement and split-brain safety of tenant groups need real `merod` processes
  (`crates/node/tests/fault/`) and a multi-node deployment. The design note is
  explicit this is the gate between the plan and production — **the cutover (S8)
  must not land without it.**

## 7. S7 — per-shard snapshots, recovery, backup

- `SNAPSHOT_FORMAT` is `crates/log/src/machine.rs:164` (currently `2`). Tagging a
  snapshot with its shard raises it; **keep a reader for the old shape and add a
  test that reads data written in the old format** (CLAUDE.md rule 4,
  compatibility doc) — or declare it part of the hard cutover.
- Make backup, recovery (`node/restore.rs`, `recovery_disk.rs`, `backup.rs`) and
  `merod inspect` iterate **every** system shard (root + each tenant), not only
  `SYSTEM_GROUP`. Grep `SYSTEM_GROUP` across the node crate and replace the
  single-group assumptions with per-shard or root-only forms (`member_addr`,
  `status`, `subscribe_applied`, metrics).

## 8. S8 — multi-tenant tests, flip on, delete the old path (the cutover)

1. **Multi-tenant `it` tests** (`tests/it/`, near `instance_orgs.rs` and the
   existing `an_orgs_tenant_group_is_seeded_with_its_record_and_members`): two
   orgs' state lands in different tenant groups led by different nodes; a
   cross-org operation is root-coordinated; failover of a tenant group keeps its
   org's control plane; a cross-shard access read is fresh under the lease. Add a
   multi-tenant **mode to `cluster_throughput`** so the per-tenant throughput win
   is actually measured. The session rows are measured now, cutover off against
   on (design note, "Throughput, measured"): exchanged refreshes leave root
   entirely and rise 10–37 %. Kept refreshes fall 60 % at lease 0, because their
   read-index rounds spread over 16 groups. Decide that trade-off (fewer
   session groups, or one round across the groups a node leads) before the
   flip. An org-writes row (many orgs writing at once) is still missing.
2. **Flip `ACTIVE = true`** as the default, and **delete the single-group path**
   (`shard_for`/`owns` collapse to always-tenant; remove the `active` parameter).
   Fix the existing suite, much of which assumes one system group.
3. **Declare the hard cutover** (CLAUDE.md "Definition of Done", compatibility
   doc): `!` in the release PR title, a `[[cutover]]` entry in
   `crates/node/api-deprecations.toml`, the release in `.github/upgrade-from` set
   to `hard-cutover:`, and mdma's `release_compat` `CUTOVERS` line. Add an
   `upgrade_cases/` case (the dir has `20_accounts.py`, `30_organizations.py`, …)
   and a `DeepCase` for the multi-tenant behaviour.
4. **Do not merge without the multi-node validation in §6.**

## 9. Definition of done for each slice (so the PR stays landable)

Each slice is its own commit that compiles, is behaviour-preserving while
`ACTIVE=false`, passes the §6 fast-local gates, and — for an area flip — is shown
green at `ACTIVE=true` isolated + the app e2e. Keep the design note and this
handoff updated as decisions are made (the identity-binding choice especially).
The cutover slice is the only one that changes shipped behaviour; it carries the
declaration in §8 and waits on real-cluster validation and a human's go.
