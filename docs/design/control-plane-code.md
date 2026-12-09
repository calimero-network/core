# Design: the control plane's code, one storage model and clear boundaries

Status: **proposed**. It is the code structure that [an elastic control plane](control-plane-at-scale.md)
builds on: that note says where the control plane's data goes (ranges that split, merge and move);
this one says how the code holding it is laid out, so each of that note's steps is a contained
change.

## Goal

- **Understandable:** a change to one area (sessions, organizations, packages) reads and touches
  that area's module, not a 10,000-line file.
- **Maintainable:** the rules that every replica must apply alike cannot reach a clock, a peer or
  another group by construction, and a storage layout change is a change to one table, not a new
  store format for everything.
- **Fast:** reads by key and by index, not scans; nothing rewrites more than it changed; builds
  and tests compile only what changed.

## Where things stand

| Part | Today | What it costs |
| --- | --- | --- |
| `crates/node/src/system.rs` | 10,300 lines: the state, shared rules, both dispatchers, the machine; `system/*.rs` another 37,000 with tests | an area's rules are spread across the file and its module |
| `calimero-node` | one crate: control-plane rules, Raft wiring, HTTP API, app runtime, peers | a one-line change recompiles it for minutes; the `it` binary runs about 850 tests |
| Storage | system state as rows ([#5725](https://github.com/calimero-network/core/pull/5725)), the node's records in app groups as hand-built byte keys (`component/{action,xcall,run_keys,step_cache,pipelines}.rs`), app state on the SDK's tables | three key schemes and encodings; each change has been a whole-store format raise |
| Cross-group flows | an invited sign-up redeems on the tenant, creates the account on root, then unbinds on root, in that order inside `api/auth.rs` | ordering bugs ([#5724](https://github.com/calimero-network/core/pull/5724)); tenant groups hold copies of root's records (56% of tenant state in `scale_load`) |
| Determinism | `apply` reads only the entry, its group's state and the logged cluster version, by convention ([`crates/node/AGENTS.md`](../../crates/node/AGENTS.md), "Rules a change must not break") | enforced in review, not by the compiler |
| `Node` (`node.rs`, 4,700 lines) | routing, peers, group registries, fresh reads, tenant sync, metrics hooks | hard to test a part without a cluster |

## The structure

### 1. One storage model for every group

Every Raft group, app or system, is a state machine whose state is **declared tables** (`Table`
with indexes, unique constraints and counts; `UnorderedMap`, `Set`) on one `Store` trait (get,
put, delete, add, range). The SDK's structures move into a shared crate that `calimero-sdk`
re-exports unchanged; the node implements `Store` over a batch's pending writes and the group's
rows, as `calimero-app-host` does for apps. `calimero-log` knows rows, batches, snapshots and
digests only.

From the declared tables, without per-feature code: snapshot, install and digest (already
row-based); `merod inspect` decoding; per-table row and byte counts on `/metrics`; and a
**version per table**, so a layout change is a migration of that table logged as an entry, not a
whole-store cutover. Keys of a family that [ranges](control-plane-at-scale.md#families-and-ranges)
will split are led by the owner's hash (SHA-256, [named there](control-plane-at-scale.md#families-and-ranges)),
so a range is a contiguous key range.

### 2. A control-plane crate that cannot do I/O

The system state, `SystemCmd`, `authorize`, `apply`, `prejudge`, effects, `types` and `proof`
move into their own crate with no tokio, network, clock or `calimero-log` engine dependency.
`apply` takes a context that exposes only the entry, its group's `Store` and the logged cluster
version, so the determinism rules are compile errors. Fuzzing (`fuzz/fuzz_targets/system_apply.rs`),
property tests and cost tests (reads and writes per command, counted on `MemStore`) run against it
without a node.

The cut is small today: the system modules, `types` and `proof` depend on each other, and on the
rest of the node through about 30 uses, all movable: rejection codes held in `node.rs`
(`REJECTED`, `QUOTA_EXCEEDED`, …), limits held in `component`, `job_node` and `api`
(`MAX_SECRET_VALUE_BYTES`, `RUNS_PER_JOB_NODE`, `MAX_UNIT_DEPTH`, …), two small types
(`SecretValue`, `PackageOrigin`), `usage::payer`, `log_safe::cbor` and one metrics hook.

### 3. Areas own their tables

Each area (fleet, packages, apps, accounts, sessions, orgs, approvals, deployments, recovery,
updates) is one module that owns its tables, its commands, `authorize`, `apply` and `prejudge`,
its entry in the effects classification, and a small typed API the other areas call. `SystemState`
becomes the set of the areas' tables; `system.rs` keeps dispatch only. The area split already
exists for rules (`system/<area>.rs`); this moves the state and the shared rules into the areas.

### 4. Cross-family flows are recorded, and fewer

- **Ownership:** a record lives in one family. Another family keeps only the projection it needs
  to judge its own commands (a member's standing, not the member's account), carried in the
  command and judged again at apply, as the [ranges note](control-plane-at-scale.md#open-questions)
  proposes for cross-family commands.
- **Flows:** a flow over several groups is a recorded state, written by its first step and moved by
  each later one (an invited sign-up: `redeemed`, `account created`, `unbound`). Each step is
  idempotent and retried by one driver, not ordered by an HTTP handler, so a crash or a race
  between two sign-ups is a state a test sets up directly.

### 5. `Node` as services

`GroupRegistry` (hosting and starting groups), `Router` (leader forwarding, read-index rounds),
`SystemClient` (`sys_write`, `sys_fresh`, `org_fresh`), `AppRuntime` (engine, calls, views,
actions), `Placement` and `Metrics`, each with the dependencies it is given. API handlers parse,
call a service and map its error; a service is tested without HTTP or a cluster, and the `it`
suite keeps the end-to-end cases.

## Steps

Each step is its own pull request, green on `./scripts/check-like-ci.py`. The ones marked
**rc.41** change a stored format and ride the cutover rc.41 already declares; later ones change no
format.

| Step | Pull request | Done when | Window |
| --- | --- | --- | --- |
| 0 | System state as rows ([#5725](https://github.com/calimero-network/core/pull/5725)) | merged | rc.41 |
| 1 | Shared storage crate; system state on tables with indexes (store format 7) | revoke-by-account reads only that account's sessions; a membership change writes one row; `scale_load` before and after | rc.41 |
| 2 | Control-plane crate (`crates/control-plane`): move as is, cut the 30 uses ([#5837](https://github.com/calimero-network/core/pull/5837), merged) | `calimero-node` builds against it; no behaviour change; the fuzz target and property tests depend on the new crate only | any |
| 3 | The node's own app-group records on tables (store format 8, snapshot format 6) ([#5827](https://github.com/calimero-network/core/pull/5827), merged) | actions, outbox, run keys, step cache, pipelines declared as tables; per-table versions in the store | rc.41, else a migration |
| 4 | Areas own their tables, one area per pull request, sessions and accounts first; first, an area applies through `Apply` and the crate reads no clock ([#5862](https://github.com/calimero-network/core/pull/5862), merged); the sessions area ([#5866](https://github.com/calimero-network/core/pull/5866), merged); the accounts area ([#5870](https://github.com/calimero-network/core/pull/5870), merged); the recovery area ([#5885](https://github.com/calimero-network/core/pull/5885), merged); the sign-up area ([#5887](https://github.com/calimero-network/core/pull/5887), merged); the orgs area ([#5894](https://github.com/calimero-network/core/pull/5894), merged); the fleet, packages, apps, compute, approvals and deployments areas together ([#5899](https://github.com/calimero-network/core/pull/5899), merged; `updates` has no tables). Done: `SystemState` keeps only what areas share (governance, the cluster version, used proofs) and the routing derived for Raft admission | `system.rs` holds dispatch only | any |
| 5 | Recorded flows: invited sign-up ([#5901](https://github.com/calimero-network/core/issues/5901)), then organization deletion ([#5902](https://github.com/calimero-network/core/issues/5902)), both in [#5929](https://github.com/calimero-network/core/pull/5929) on the 1.0.0 cutover: root records an invite to unbind as the sign-up's account commits (`Orgs::unbinding`) and its leader drives it (`Node::settle_sign_ups`); a deletion is one root entry whose later steps each node's reconcile takes, and a tenant mirror names the group it was read from, so one of a deleted organization lands on no organization that took its id | each step's crash and race is a test | any, behind a feature gate after 1.0.0 |
| 6 | `Node` as services, an area at a time as it is touched ([#5778](https://github.com/calimero-network/core/issues/5778), [#5771](https://github.com/calimero-network/core/issues/5771)) | handlers call services; services tested without a cluster | any |

Performance work that falls out of these, measured with `scale_load` at 1k, 10k and 100k users:
a cache of decoded rows for access checks (read side only,
[#5905](https://github.com/calimero-network/core/issues/5905)), snapshots by size
(`snapshot_scale_bytes`) and then of what changed since a follower's last
([#5518](https://github.com/calimero-network/core/issues/5518)), and fewer cross-group reads on
the request path ([#5676](https://github.com/calimero-network/core/issues/5676),
[#5906](https://github.com/calimero-network/core/issues/5906),
[#5907](https://github.com/calimero-network/core/issues/5907)).

## Open questions

- **The shared crate's name and what it holds.** At least the key and value encoding, `Store`,
  `MemStore`, `Table` and the collections; `#[derive(Record)]` needs a crate-path option so code
  outside `calimero-sdk` can use it.
- **Per-table versions before 1.0.** Step 3 is the last cheap moment to add them; after 1.0 a
  release may not break a cluster, and a version per table is what lets a layout change ship
  without one.
- **Order of 2 and 3.** Step 2 is mechanical and unlocks faster builds; step 3 must ride rc.41 to
  avoid a migration. If rc.41 is close, 3 goes first.
