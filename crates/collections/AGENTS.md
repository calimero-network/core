# calimero-collections - tables and collections over an ordered key-value store

## Package Identity

- **Crate**: `calimero-collections` (`publish = false`); builds for the host and `wasm32-wasip2`
- **Entry**: `src/lib.rs`; `encoding/{key,value}.rs` (order-preserving tuple keys, deterministic CBOR values), `store.rs` (the `Store` and `RangeCursor` traits, the run limits, `check_key`; `store/mem.rs`: `MemStore`), `table.rs` (`Table`, `Record`, `FindOpts`, `Page`, `Iter`, `Progress`), `commons.rs` (`KeyPath`, paged reads, counts, clears, checked keys; `#[doc(hidden)]`, shared with `calimero-sdk`'s own collections), `collections.rs` (the `StateField` and `Nestable` traits; `collections/{cell,counter,frozen,map,set,slots,text,vector}.rs`), `error.rs` (`StorageError`, `TableError`, `RunLimit`), `search.rs` (`SearchOpts`, `SearchMode`, `Found`, `SearchResults`, the host's raw page)
- **Docs**: [Tables & collections](https://calimero-network.github.io/core/build/collections/), [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)

## What This Crate Does

The storage half of the app SDK, with no host bindings: the encoding every app shares, the
`Store` trait (one-to-one with the `calimero:app/storage` interface), tables with indexes,
unique constraints and counts, and the nestable collections (`UnorderedMap`, `Set`, `Vector`,
`Cell`, `Counter`, `Frozen`, `Text`). Two users:

- **`calimero-sdk`** re-exports every item under its own paths (`calimero_sdk::table`,
  `calimero_sdk::encoding`, `calimero_sdk::collections`, ..) and names each collection on the
  host's store (`calimero_sdk::Table<T>` is `Table<T, HostStore>` in an app). The collections
  that read the run's environment or describe themselves in the ABI (`List`, `PerUser`,
  `RichText`) stay in the SDK, and take their slot in maps and vectors through
  `__collection_value!`.
- **`calimero-control-plane`** keeps the system state in them over its own store, the system group's
  rows (`crates/control-plane/src/system/rows.rs`); the layout is the same as an app's.

The SDK's [`AGENTS.md`](../sdk/AGENTS.md) holds the collections' operations and the key
layout, which is the cross-language contract; it applies here unchanged.

## Rules

- Nothing here reaches the host: `Store::search` defaults to "declares no search fields", and
  the SDK's `HostStore` answers it through `env::search_query`. `DefaultStore` here is
  `MemStore`; the SDK's is `HostStore` in the guest.
- A change to a key layout or a value encoding is a storage format change for every app and
  for the node's system state: it raises the node's `STORE_FORMAT` too.
- The `#[doc(hidden)]` items (`commons`, `collections::slots`'s helpers, `collections::text`'s
  internals, `Iter::from_batches`) are for `calimero-sdk`'s collections, not an API.

## Verify

`cargo test -p calimero-collections`, `cargo test -p calimero-sdk` (the SDK's tests cover the
re-exports and the guest build) and `cargo clippy -p calimero-collections --all-targets -- -D warnings`.
