# calimero-control-plane - the system group's state and rules

## Package Identity

- **Crate**: `calimero-control-plane` (`publish = false`)
- **Entry**: `src/lib.rs`; `system.rs` (the state, shared rules and queries, both dispatchers,
  `SystemMachine`), `system/<area>.rs` (one per `Area`: `fleet`, `packages`, `apps`, `compute`,
  `accounts`, `recovery`, `approvals`, `deployments`, `sign_up`, `orgs`, `updates`),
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

## Verify

```bash
cargo test -p calimero-control-plane                  # unit, property and cost tests, on MemGroup
cargo clippy -p calimero-control-plane --all-targets -- -D warnings
scripts/fuzz.sh system_apply 60                       # apply_entry on arbitrary entries
```

The node's own tests of the machine in the log (`cargo test -p calimero-node --lib --features
testing`, `tests/it/cluster/system_group.rs`) cover the adapters.
