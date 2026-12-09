# calimero-collections - tables and collections over an ordered key-value store

The storage half of the app SDK, with no host bindings: the key and value encoding every app shares, the `Store` trait (one-to-one with the `calimero:app/storage` interface), tables with indexes, unique constraints and counts, and the nestable collections (`UnorderedMap`, `Set`, `Vector`, `Cell`, `Counter`, `Frozen`, `Text`).

- **Crate**: `calimero-collections` (`publish = false`); builds for the host and `wasm32-wasip2`.
- **Docs**: [Tables & collections](https://calimero-network.github.io/core/build/collections/), [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables).

```bash
cargo test -p calimero-collections
cargo test -p calimero-sdk          # the re-exports, the guest build, the SDK's own collections
cargo clippy -p calimero-collections --all-targets -- -D warnings
```

## Who uses it

```mermaid
flowchart LR
    subgraph col["calimero-collections"]
        T[Table]
        C["UnorderedMap · Set · Vector<br/>Cell · Counter · Frozen · Text"]
        ST["trait Store"]
        ENC["encoding::key · encoding::value"]
        T --> ST
        C --> ST
        T --> ENC
        C --> ENC
    end
    SDK["calimero-sdk<br/>HostStore: calimero:app/storage"] -->|"re-exports every item,<br/>names it on HostStore"| col
    SDKC["calimero-sdk's List · PerUser · RichText"] -->|"commons, slots,<br/>__collection_value!"| col
    NODE["calimero-control-plane<br/>system/rows.rs: Store over the group's rows"] -->|"system state:<br/>Table, UnorderedMap, Set, Cell"| col
    TEST["tests"] -->|MemStore| col
```

- **`calimero-sdk`** re-exports every item under its own paths (`calimero_sdk::table`, `calimero_sdk::encoding`, `calimero_sdk::collections`, ..) and names each collection on the host's store (`calimero_sdk::Table<T>` is `Table<T, HostStore>` in an app).
  The collections that read the run's environment or describe themselves in the ABI (`List`, `PerUser`, `RichText`) stay in the SDK, built on this crate's `commons` and `slots` helpers, and take their slot in maps and vectors through `__collection_value!`.
- **`calimero-control-plane`** keeps the system state in them over its own store, the system group's rows ([`crates/control-plane/src/system/rows.rs`](../control-plane/src/system/rows.rs)); the layout is the same as an app's.

The SDK's [`AGENTS.md`](../sdk/AGENTS.md) holds the collections' operations and the encoding contract a TypeScript SDK must match; it applies here unchanged.

## The store underneath

Everything is built on five calls, the same five the host gives an app:

| `Store` call | What it does | Run limits |
| --- | --- | --- |
| `get(k)` | the value at `k` | - |
| `put(k, v)` / `delete(k)` | write or remove one key | a write each |
| `add(k, delta)` | add to the CBOR integer at `k` without reading it, so two runs that count do not conflict | a write |
| `range(start, end, reverse)` | open a cursor over `[start, end)`; each `next(max)` is one host call returning at most 1,000 entries | - |

A run may make at most 10,000 writes and write at most 1 MiB (`MAX_RUN_WRITES`, `MAX_RUN_BYTES`), and a key is at most 1,024 bytes; the SDK stops at 1,023 (`MAX_SDK_KEY_BYTES`) so the bounds it derives (`key ++ 0x00`, `prefix ++ 0xFF`) still fit.
`MemStore` implements the same semantics in memory for tests, and counts what a guest would pay: host calls, writes, bytes read and written, entries a cursor pulled.

## Keys: ordered tuples

Every key is a tuple of `KeyPart`s, encoded so that **byte order equals tuple order** (`encoding/key.rs`). That one property is what makes ranges, prefixes and pages work on a plain ordered key-value store.

```text
part        tag    payload                                   sorts
None        0x00   -                                         first
Bool        0x10   0x00 | 0x01                               false < true
Int(i128)   0x20   16 bytes big-endian, sign bit flipped     numerically, negatives first
Str         0x30   UTF-8, 0x00 escaped as 0x00 0xFF, 0x00 0x00 end    bytewise
Bytes       0x40   raw,   0x00 escaped as 0x00 0xFF, 0x00 0x00 end    bytewise

("todos", "m", "user:1")  ->  30 'todos' 00 00 | 30 'm' 00 00 | 30 'user:1' 00 00
```

- **A prefix of parts is a prefix of bytes**, so "every key starting with `(name, "m")`" is the range `[prefix, prefix ++ 0xFF)` (`commons::bounds`): no tag reaches `0xFF`.
- **`encode_prefix`** drops the last string or bytes part's `00 00` end, so `"user:"` matches `"user:1"` and `"user:22"`: that is `starts_with`.
- **Values are deterministic CBOR** (`encoding/value.rs`, over `calimero-cbor`): the same value is always the same bytes, so every node writes identical state, and NaN is refused.

## Key layout

Every collection's keys start with its path: the state field's name, `(name)`, then a one-letter kind.

| Collection | Content | Bookkeeping |
| --- | --- | --- |
| `Cell<T>` | `(name, "v")` = value | - |
| `Counter` | `(name, "n")` = integer, moved with `add` | - |
| `UnorderedMap<K, V>` | `(name, "m", key..)` = value | `(name, "n")` = count |
| `Set<T>` | `(name, "s", element..)` = CBOR `null` | `(name, "n")` = count |
| `Vector<T>` | `(name, "e", Int(position))` = value, positions `0..len` | `(name, "n")` = length |
| `Frozen<T>` | `(name, "f", Bytes(sha256))` = value | - |
| `Text` | `(name, "r", start)` = a run of characters; `(name, "h")`, `(name, "x", id)` = the B+ tree's root and nodes; `(name, "l", start)` = a run's leaf | `(name, "n")` = live length, `(name, "i")` = next id |
| `Table<T>` | `(name, "r", key..)` = record | `(name, "i", index, fields.., key..)` and `(name, "u", name, fields..)` hold the record's key; `(name, "c", name, fields..)` = a count; `(name, "n")` = length, `(name, "l")` = "the length is kept" |

The table's layout is in [`table.rs`](src/table.rs)'s module docs, `Text`'s in [`text.rs`](src/collections/text.rs) and [`text/runs.rs`](src/collections/text/runs.rs).

### Collections inside collections

A map's (or vector's, or `PerUser`'s) value can itself be a collection: `UnorderedMap<String, Vector<Post>>` is a `Vector` per key, each with its own keys, never serialized whole.

```text
UnorderedMap<String, Vector<u32>>  "feeds"

  ("feeds", "c", Bytes(encode(("alice",))), "e", Int(0))   alice's vector, position 0
  ("feeds", "c", Bytes(encode(("alice",))), "n")           alice's vector's length
  ("feeds", "c", Bytes(encode(("bob",))),   "e", Int(0))   bob's vector
  └─ map path ┘└────── KeyPath::child ──────┘└ the vector's own keys ┘
```

- **`KeyPath`** (`commons.rs`) is where a collection's keys start: `KeyPath::root(name)` for a state field, `path.child(key)` for a value under a key. Every collection is built with `Nestable::at(path, store)`, and `with_store(name, ..)` is `at(KeyPath::root(name), ..)`.
- **The slot traits** (`collections/slots.rs`) decide what a container answers per kind of value: `MapValue`, `VecElement`, `UserValue`. A plain serde value is one entry and `get` answers `Option<V>`; a collection is a handle (`get` reads nothing) and `remove` deletes its rows a batch at a time. `__collection_value!` implements the three traits for a collection type by calling the `slots::collection_*` functions.
- **Iterating a map of collections** skips over each key's rows (two host calls per key), and a key whose collection was emptied, leaving only zero counts behind (`slots::is_bookkeeping`), is not a key any more.

## How a read works

Every multi-row read is one of two shapes, over the same bounds (`commons::read_bounds`: the base, then `from`, `to` and a cursor from the previous page):

```mermaid
flowchart TD
    Q["page / range / prefix / starts_with / scan / find"] -->|"FindOpts: limit, cursor, reverse, from, to"| RP["commons::read_page<br/>reads limit + 1 entries"]
    RP --> P["Page { items, next }<br/>next = base64url of the last key"]
    I["iter / iter_with / prefix_iter / scan_iter / find_iter"] --> IE["commons::iter_entries<br/>one cursor, a batch per host call"]
    IE --> IT["Iter&lt;T&gt;: lazy, fused,<br/>an error is yielded once and ends it"]
```

- **A page** reads `limit + 1` entries to know whether a `next` follows (`limit` defaults to 100, at most 1,000). The cursor is the last key, base64url-encoded; it must lie under the same base, so a cursor from another index or prefix is `BadCursor`. It is not signed: a forged one can only move a read within its own base.
- **An `Iter`** opens one range and pulls a batch per host call as the loop reaches it: nothing is read ahead, and `take`, `find` or `break` read no further batch.
- **Internal walks** (count, retain, the vector's shifts, `Text`'s load) use `commons::scan`/`entries`: the same one cursor, iterated while the loop writes to the store.
- **`UnorderedMap` and `Set`** share every ordered read and bulk removal (`collections/sorted.rs`); they differ only in how an entry decodes.

## What writes cost

A run has 10,000 writes; these are the counts that matter:

| Operation | Writes |
| --- | --- |
| map `insert` of a new key, set `insert` | 2 (the entry, an `add` to the count) |
| map `extend`, set `extend`, vector `extend` of `n` | `n` + 1 (one `add` for all) |
| vector `push` / `pop` / `swap_remove` | 2 / 2 / at most 3 |
| vector `insert` / `remove` at `i` | one per element after `i`, + 1 |
| table `insert` | 1 + indexes + uniques + counts + 1 (length) |
| table `update` | 1 + only the index, unique and count entries that changed |
| `clear` | one per stored row, a batch at a time |
| `Text` edit | the run, its leaf and the leaf's ancestors; refused whole (`EditTooLarge`) if it would pass a run's limits |

Anything that could pass the limit has a bounded form: `clear_some(max)` (map, set, vector, table) and `Table::remove_by(index, prefix, max)` return `Progress { removed, done }`, to be called again from a timer until `done`.

## Module map

```mermaid
flowchart TD
    lib["lib.rs<br/>re-exports"]
    lib --> table["table.rs<br/>Table, Record, FindOpts, Page, Iter, Progress"]
    lib --> colls["collections.rs<br/>StateField, Nestable"]
    colls --> each["cell · counter · frozen · map · set · vector · text"]
    colls --> slots["slots.rs<br/>MapValue, VecElement, UserValue,<br/>collection_* and __collection_value!"]
    colls --> sorted["sorted.rs<br/>map and set's ordered reads"]
    each --> text_runs["text/runs.rs<br/>runs and their B+ tree"]
    table --> commons["commons.rs<br/>KeyPath, keys, pages, cursors, counts, clears"]
    each --> commons
    slots --> commons
    sorted --> commons
    commons --> store["store.rs<br/>Store, RangeCursor, limits; store/mem.rs: MemStore"]
    commons --> enc["encoding/key.rs · encoding/value.rs"]
    lib --> err["error.rs<br/>StorageError, TableError, RunLimit"]
    lib --> search["search.rs<br/>SearchOpts, Found, SearchResults"]
```

| File | What it holds |
| --- | --- |
| `src/lib.rs` | The crate docs and the public API, re-exported |
| `src/encoding/key.rs` | `KeyPart`, `encode`, `encode_prefix`, `decode`, `ToKey`/`FromKey` for scalars, options and tuples up to 4 |
| `src/encoding/value.rs` | Deterministic CBOR: `to_vec`, `from_slice`, the integer forms `add` keeps |
| `src/store.rs`, `src/store/mem.rs` | `Store`, `RangeCursor`, the host's limits, `check_key`; `MemStore` with cost counters |
| `src/commons.rs` | `KeyPath`, `collection_key`, `read_value`, `read_count`, `add_count`, `read_page`, `iter_entries`, `scan`/`Entries`, `until_failure`, `clear_prefix`, `delete_some`, `key_after` |
| `src/table.rs` | `Table`: records, indexes, unique constraints, counts, the stored length, search |
| `src/collections.rs` | `StateField` (the ABI's field kind) and `Nestable` (build at a `KeyPath`) |
| `src/collections/{cell,counter,frozen,map,set,vector}.rs` | One collection each |
| `src/collections/sorted.rs` | Pages, iterators, `retain` and `clear_some` for `UnorderedMap` and `Set` |
| `src/collections/slots.rs` | What a map, vector or `PerUser` holds per slot; `__collection_value!` |
| `src/collections/text.rs`, `text/runs.rs` | `Text`: Fugue over runs in a counted B+ tree; an edit is planned, checked against the run's limits, then written |
| `src/error.rs` | `StorageError`, `TableError`, `RunLimit` |
| `src/search.rs` | Full-text search options and results; the host keeps the index |

Each module's tests live beside it in `src/<module>/tests.rs` (`#[cfg(test)] mod tests;`), so the module file holds only the code; `src/test_support.rs` builds a collection on a fresh `MemStore`, and `Refusing` is a `MemStore` that refuses one chosen write as the host refuses one past a run's limits.

## Rules

- **The layout is a storage format.** A change to a key layout or a value encoding is a storage format change for every app and for the node's system state: it raises the node's `STORE_FORMAT` and keeps a reader for the old shape ([Compatibility](https://calimero-network.github.io/core/operate/compatibility/)). The TypeScript SDK encodes the same bytes.
- **Nothing here reaches the host**: `Store::search` defaults to "declares no search fields", and the SDK's `HostStore` answers it through `env::search_query`. `DefaultStore` here is `MemStore`; the SDK's is `HostStore` in the guest.
- **The `#[doc(hidden)]` items** (`commons`, `collections::slots`'s helpers, `collections::text`'s internals, `Iter::from_batches`, `Iter::failed`) are for `calimero-sdk`'s collections, not an API; changing one means changing `crates/sdk/src/collections/` too.
- **Counts move with `add`, never read-modify-write**, so two runs inserting into one map do not conflict over its count. The exceptions are documented where they are: `Counter::increment` reads, and a table writes its length once by counting when it finds none.

## Gotchas

- **`len` is a stored count, not a scan.** A map of collections keeps no count (count its `keys()`); a table stored before tables kept a length counts its records until its next insert or removal writes the row.
- **A cursor reads the state as of its first batch**, so writes a loop makes are not met again: that is what lets `retain` delete as it reads.
- **`Text` ids are stable, indices are not.** An editor anchors an edit to the id of the character it follows (`insert_after`, `delete_ids`); an index edit from a stale view lands somewhere else.
- **Unique constraints follow SQL `NULL`**: an entry with a `None` part is neither written nor checked.
- **A failed bulk write keeps what it wrote, and counts it.** `extend` (map, set, vector), `retain` (map, set), `clear_some` (map, set, vector) and vector `truncate` stop at the first value that fails to encode or decode, or the first write the host refuses (`RunLimit`: nothing written for it, the run goes on), move the count or length by what they did (`commons::until_failure`), and return the error. Vector `truncate` deletes last first, so the positions stay dense. Vector `insert`, `remove` and `retain` shift elements and cannot be left consistent halfway; an app that answers `Ok` after a `StorageError` keeps the run's earlier writes, so pass it on with `?`.

Part of [crates/](../AGENTS.md).
