# calimero-control-plane - the system group's state and rules

## Package Identity

- **Crate**: `calimero-control-plane` (`publish = false`)
- **Entry**: `src/lib.rs`; `system.rs` (the state, shared rules and queries, both dispatchers,
  `SystemMachine`), `system/<area>.rs` (one per `Area`: `fleet`, `packages`, `apps`, `compute`,
  `accounts`, `sessions`, `recovery`, `approvals`, `deployments`, `sign_up`, `orgs`, `updates`),
  `system/joint.rs` (the accounts area's joint accounts, and how their consent is judged),
  `system/differences.rs` (the apps area's record of differences between replicas),
  `system/rows.rs` (the store, its tables, maps, sets and cells; `rows/mem.rs`: `MemGroup`),
  `system/{cluster_version,effects,prejudge,rejection,codes,routing,shard,tenant_sync,state_caps}.rs`,
  `types.rs` (the records), `proof.rs` (consents and signed statements), `origins.rs`
  (registered web origins), `secrets.rs`, `limits.rs`, `usage.rs`, `stored.rs`, `log_safe.rs`
- **Docs**: [System group](https://calimero-network.github.io/core/protocol/system-group/),
  [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)

## What This Crate Does

Everything every replica of a system group (root, a tenant, a session group) must apply alike:
the state as `calimero-collections` tables over the group's rows, `SystemCmd`, the proof each
command carries (`authorize`), `apply`, `prejudge`, what an entry may change for live views
(`effects::effect_of`), the feature gates (`cluster_version`) and the records it keeps. The
node's mental model of these rules is in [`crates/node/AGENTS.md`](../node/AGENTS.md); it holds
here unchanged.

`calimero-node` runs it: its `system::SystemMachine` is a `calimero_log::Machine` around this
crate's (`apply_entry`, `attach_store`, `committed`, `reopen`), hands it the group's rows
(`LogRows`, `LogTx` over `GroupState` and `StateTx`), counts an entry that does not decode in its
metrics, and sends each applied entry's effect to the watching views. The node re-exports
`system`, `types`, `proof`, `stored` and `origins` under its own paths.

## Rules

- **No I/O.** No tokio, network, HTTP, clock or `calimero-log` dependency: the store reaches
  its group only through `rows::GroupRows` and `rows::RowWrites`. A clock read, a random draw
  or a peer call belongs to the node, which logs what it saw in the command.
- **Same bytes.** Apply's answers and the statements a proof signs keep their keys' order:
  `serde_json`'s `preserve_order` is on here, as it was inside the node; never drop it.
- **Shared constants.** `limits::MAX_COMPUTE_FUEL` and `MAX_ACTIVE_RUNS` copy
  `calimero-app-host`'s; the node fails to compile when they differ.
- The node's rules list ("Rules a change must not break") applies to every change here.

## Areas own their tables

An area that owns its tables holds them in a struct of its own, a field of `SystemState`
(`fleet: fleet::Fleet`, `packages: packages::Packages`, `apps: apps::Apps`, `compute: compute::Compute`,
`accounts: accounts::Accounts`, `sessions: sessions::Sessions`, `recovery: recovery::Recovery`,
`approvals: approvals::Approvals`, `deployments: deployments::DeploymentTables`,
`sign_up: sign_up::SignUps` and `orgs: orgs::Orgs`; `updates` has no tables), and other areas reach them through its methods
([design, section 3](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)).
The struct is `#[serde(flatten)]` and loads, flushes and writes each field under the name it had
as `SystemState`'s own (`attach`, `flush`, `write`), so a move changes no row or JSON key.
`SystemState` keeps only what several areas share (governance, the cluster version, used
proofs and their expiry) and the routing it derives for Raft admission (tenant groups, the
root's mirror, formed groups).

**Families are led by their owner's hash.** A table of a family that
[ranges](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-at-scale.md#families-and-ranges)
will split (`orgs`, `accounts`, `sessions`) sets `rows::Collection::FAMILY`, so each record's key
is led by `shard::owner_hash` of its first part; an index that finds records by owner leads its
entries with a `<field>#` field that answers `rows::lead`, and is found with `rows::owned(family,
owner)` (a debug build stops on a find without the lead, which would find nothing). `OrgRows`
leads the organization's record and its member maps the same way.

## Determinism

Every replica applies the same entries and must reach the same state and answer, so what an
entry does depends on the entry and the state only:

- **An area sees `Apply`, not the machine.** `system::Apply` holds the state, the shard (`role`) and the cluster's name; an area's `apply(m: &mut Apply, cmd)`
  reaches nothing else of `SystemMachine` (its routing cache, its registries epoch), so a change
  that would read them does not compile.
- **No clock, environment or randomness.** `clippy.toml` disallows `SystemTime::now`,
  `Instant::now`, `std::env::var*`, `thread::sleep` and `SystemRandom::new`, and the
  randomly ordered `HashMap` and `HashSet`; CI's clippy (`-D warnings`) fails on a use. Time comes
  from the entry (`at`, `now`), stamped once by the proposing node. A use outside apply (a
  test's key, the routing cache's lookups) carries an `#[allow]` with its reason.
- **Apply reads rows, not the read cache.** A table that sets `rows::Collection::CACHED`
  (`AccountRows`, `RefreshRows`) keeps that many decoded records for the node's reads, the
  access checks of every request. `Rows::get` uses it only when `Store::reads_cached` holds:
  outside `apply_entry` (`Store::applying`) and with no pending or dirty row, so apply and a
  batch's later entries always read the rows. A committed write drops its key, and a reopen
  (a snapshot installed) starts it empty. Regressions: `rows_tests`'
  `apply_reads_the_rows_not_the_cache`, `a_cached_record_is_dropped_by_a_committed_write`,
  `a_snapshot_install_drops_the_cached_records`.

## Verify

```bash
cargo test -p calimero-control-plane                  # unit, property and cost tests, on MemGroup
cargo clippy -p calimero-control-plane --all-targets -- -D warnings
scripts/fuzz.sh system_apply 60                       # apply_entry on arbitrary entries
```

The node's own tests of the machine in the log (`cargo test -p calimero-node --lib --features
testing`, `tests/it/cluster/system_group.rs`) cover the adapters.
