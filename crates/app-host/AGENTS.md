# calimero-app-host - the host core of `calimero:app`

## Package Identity

- **Crate**: `calimero-app-host` (`publish = false`); engine-neutral, no wasmtime. Feature `testing` exposes `MemoryFiles` and `HostCore::peak_buffered`.
- **Spec**: [App execution](https://calimero-network.github.io/core/protocol/execution/) ([Kinds of run](https://calimero-network.github.io/core/protocol/execution/#kinds-of-run), [Storage](https://calimero-network.github.io/core/protocol/execution/#storage), [Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness)), [The env API](https://calimero-network.github.io/core/build/host-functions/), [Execution limits](https://calimero-network.github.io/core/protocol/limits/#execution-limits), [Blobs](https://calimero-network.github.io/core/protocol/blobs/), [Compute and actions](https://calimero-network.github.io/core/protocol/compute-actions/).
- **Users**: `calimero-app-engine-wasmtime` (maps the WIT world onto it), `calimero-node` (builds one per run and applies the `Outcome`), `calimero-sdk`'s test harness and `meroctl local compute run`.

## What This Crate Does

An app is a `calimero:app` WASM component. The **engine** runs its code; the **host core** answers every call the code makes to the outside world. `HostCore` is the only code that reads or writes app state, applies policy, or serves time and randomness, and it knows nothing of wasmtime: an engine maps each WIT import one-to-one onto a `HostCore` method and returns `HostCore::finish(..)` as the run's `Outcome`.

```mermaid
flowchart LR
    node["calimero-node<br/>(executor)"] -- "HostCore::new(..)<br/>.with_*(providers)" --> core
    node -- "Engine::invoke(app, core, budget)" --> engine
    engine["Engine<br/>(app-engine-wasmtime)"] -- "runs" --> guest["app component<br/>(guest code)"]
    guest -- "WIT imports:<br/>storage, emit, xcall, files, ..." --> engine
    engine -- "one method per import" --> core["HostCore<br/>(this crate)"]
    core -- "reads" --> state[("StateView<br/>committed state")]
    core -- "asks" --> providers["providers:<br/>Directory, BlobHost, Files,<br/>Runs, SearchHost, XcallHost,<br/>ActionHost, HttpHost"]
    engine -- "HostCore::finish(status, result, usage)" --> outcome["Outcome<br/>diff, events, xcalls, ..."]
    outcome --> node
```

What one run looks like from the host core's side:

```mermaid
sequenceDiagram
    participant N as node
    participant E as engine
    participant H as HostCore
    N->>H: new(app_id, state, applied_index, invocation, directory)
    N->>H: with_files / with_blobs / with_deadline / ...
    N->>E: invoke(prepared, host, budget)
    loop every host call the guest makes
        E->>E: take FUEL_HOST_CALL
        E->>H: storage_put(key, value), emit(event), ...
        H-->>E: Ok(answer) | Ok(Err(soft error)) | Err(HostDenied)
        E->>H: take_host_fuel()
    end
    E->>H: finish(status, result, usage)
    H-->>N: Outcome
```

## Source Map

`src/lib.rs` declares the modules and re-exports the public API. The provider traits (what the node implements) sit at the crate root; the host calls (what the guest reaches) sit under `src/core/`, one module per WIT area.

| File | Holds |
|------|-------|
| `core.rs` | `HostCore`: fields, `new`, the `with_*` builders, the gates every area shares (`is_logged_write`, `is_compute`, `denied`, fuel, the deadline, read-set notes) and `finish` |
| `core/storage.rs` | `storage.*`, `range.*`, `rebuild.*`; `CursorId`, `MAX_KEY_BYTES`, `MAX_RANGE_BATCH*`, `MAX_OPEN_CURSORS` |
| `core/run_limit.rs` | `RunLimit`, `RunLimitKind`, `MAX_WRITES`, `MAX_RUN_BYTES` and the counters every write goes through |
| `core/context.rs` | `context.*` (caller, `via`, org, roles, teams, grants, links), `unique_id`, clocks, randomness, `log` |
| `core/events.rs` | `emit` and its `EMIT_*` soft errors |
| `core/xcall_ops.rs` | `xcall.send` (outbox) and `xcall.call`/`view`/`batch` (synchronous) |
| `core/action_ops.rs` | `start_action`, `action.*` (`action_usage` included), `http_send` |
| `core/blob_ops.rs` | `blobs.info`, `blobs.grant`, the `BlobRef` check on `storage_put` |
| `core/search_ops.rs` | `search.query` |
| `core/crypto_ops.rs` | `crypto.sign`, `crypto.verify`, `MAX_CRYPTO_DATA_BYTES` |
| `core/file_ops.rs` | `files.*`, `writer.*`, `reader.*`, `runs.publish`/`uploader`/`grant-export` |
| `core/compute_ops.rs` | the `job` interface inside a compute run, `runs.start`/`cancel`, the result cap |
| `types.rs` | `Invocation`, `InvocationKind`, `Caller`, `Budget`, `Outcome`, `Status`, `Directory`, `HostDenied` |
| `abi.rs` | `Abi::from_json`: method kinds and attributes from the bundle's `calimero:abi` section |
| `engine.rs` | the `Engine` trait, `Prepared`, `PrepareError` |
| `state.rs` / `overlay.rs` | `StateView`, `stored_key`; the run's versioned writes and lazy cursors |
| `read_set.rs` | `ReadSet`, `SystemRead`: what a live view read |
| `fuel.rs` | the host-work fuel table and `SearchBudget` |
| `time.rs` | the clocks and the random source each kind of run sees |
| `action.rs`, `xcall.rs`, `blobs.rs`, `search.rs`, `files.rs`, `runs.rs` | provider traits, their `No*` defaults, wire types, keys and limits; `files/memory.rs` is `MemoryFiles` |
| `units.rs` | `UnitMeter`: an app's reported usage by unit, shared with the node; `is_unit`, the `USAGE_*` soft errors |
| `entry.rs` | `entry_bytes`: the size of the log entry a node writes for a run |

Tests: unit tests sit beside their module (`src/<module>/tests.rs`); the integration tests are one binary, `tests/it/main.rs`, with a module per area (`storage`, `ranges`, `context`, `events`, `abi`, `live_views`, `blobs`, `search`, `fuel`, `xcalls`, `actions`, `files`, `compute`, `runs`) and shared fixtures in `tests/it/common.rs` (`NoDirectory`, `inv`, `core_for`, `empty_host`, `compute_inv`, `finish_ok`, ...).

## Three Kinds of Answer

Every host call answers in one of three ways, and the difference decides whether the guest can handle it:

```mermaid
flowchart TD
    call["host call"] --> fuel["owe fuel for the bytes handed in<br/>(always, before any check)"]
    fuel --> policy{"may this kind<br/>of run do it?"}
    policy -- no --> denied["Err(HostDenied)<br/>engine traps: Trap(HostDenied)"]
    policy -- yes --> check{"within limits,<br/>well formed?"}
    check -- no --> soft["Ok(Err(soft error))<br/>a fixed pub const string, or RunLimit;<br/>nothing kept or counted"]
    check -- yes --> ok["Ok(Ok(answer))<br/>owe fuel for the work"]
```

- **`Err(HostDenied)`**: a policy refusal (a view writing, a key over 1 KiB, an unknown blob, an unknown handle). The engine traps the run.
- **`Ok(Err(..))`**: the WIT `result<_, string>` error, a soft error the guest sees and may handle. Every soft error is a fixed `pub const` string (or a `RunLimit`), so every engine and SDK matches the same text, and every node answers the same.
- **`Ok(Ok(..))`**: the answer.

## Who May Call What

`InvocationKind` names the entry point. A **logged write** (call, timer tick, `init`, xcall delivery) becomes a log entry and may change state; a **compute run** is an `Action` invocation that carries `Invocation.compute`; a **plain action** is one without it. Outside these cells the call is `HostDenied`.

| Host call | Call | Timer | Init | Deliver | View | Action | Compute | Migrate |
|-----------|:----:|:-----:|:----:|:-------:|:----:|:------:|:-------:|:-------:|
| `storage_get`, `range_*` | ✓ | ✓ | ✓ | ✓ | ✓ | | | ✓ |
| `storage_put/delete/add`, `emit`, `unique_id`, `xcall_send` | ✓ | ✓ | ✓ | ✓ | | | | |
| `start_action` | ✓ | ✓ | | ✓ | | | | |
| `http_send` | ✓ | ✓ | | ✓ | | ✓ | | |
| `xcall_call` | ✓ | ✓ | | | | ✓ | | |
| `xcall_view`, `xcall_batch` (views only) | ✓ | ✓ | | | ✓ | ✓ | | |
| `action_key/view/call`, `action_usage` | | | | | | ✓ (with `with_action`) | | |
| `blobs_info`, `blobs_grant` | ✓ | ✓ | ✓ | ✓ | ✓ | | | |
| `search_query` | | | | | ✓ | | | |
| `crypto_sign`, `crypto_verify` | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | | |
| `files_create`, `writer_write/finish` | ✓ | ✓ | ✓ | ✓ | | | ✓ | |
| `files_open`, `reader_read` | | | | | | | ✓ (inputs only) | |
| `bytes_open`, `reader_read` | ✓ | ✓ | | | ✓ | | | |
| `bytes_stream` | | | | | ✓ | | | |
| `files_info` | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ (inputs only) | |
| `files_uploader` | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | | |
| `files_grant_export` | ✓ | ✓ | ✓ | ✓ | ✓ | | | |
| `compute_publish`, `compute_start/cancel` | ✓ | ✓ | ✓ | ✓ | | | | |
| `compute_progress` | | | | | | | ✓ | |
| `rebuild_*` | | | | | | | | ✗ (migrations are not enabled) |

A compute run also sees a constant context (see Compute runs below), and `org_role_strict` is refused in a migration.

## Contract

### Construction and the outcome

- `HostCore` is `Send + 'static` (a wasmtime `Store`'s data): `HostCore::new(app_id, Arc<dyn StateView>, applied_index, Invocation, Arc<dyn Directory>)` owns or shares its inputs and returns `Err(InvalidInvocation)` for a `Timer` without `TimerCtx`, a `TimerCtx` on any other kind, or a `ComputeCtx` on anything but an `Action` (`RunOutsideAction`).
- Providers default to ones that offer nothing: `NoBlobs`, `NoSearch` (every table "declares no search fields"), `NoHttp` (refused), `NoFiles` (nothing exists, `create` is `"files are not enabled"`), `NoRuns`, no action host, no xcall host (`XCALL_SYNC_UNAVAILABLE`), an empty `Abi`.
- `finish(status, result, usage)`: any status but `Ok` empties everything the run would have changed (diff, events, xcalls, started actions, new files, published outputs, compute starts and cancels); the result, the logs and the HTTP exchanges stay. `usage.writes` is the core's own count; `Usage.peak_memory` is set by the engine.
- `Outcome::logs` are the app's own lines and may hold user data, so `HostCore` keeps none unless its embedder asks with `with_logs(true)` (default off: `log` drops each line at once), at most `MAX_LOG_BYTES` (64 KiB) then one `[log truncated]` line: a development node (`Config::app_logs`, `--dev`) and `meroctl local compute run` ask, a production node and a job node never do. Regression: `a_host_keeps_no_log_lines_unless_its_embedder_asks`. `Outcome`'s `Debug` prints only their count (`an_outcomes_debug_counts_its_log_lines_and_never_prints_them`), and the node stores none of them.
- The executor, not this crate, refuses a log entry over 1 MiB. That check covers the diff and the events together, so a run within every event limit can still be refused as "entry too large".
- `entry_bytes(EntryOf, EntryIds, &Outcome)` (`entry.rs`) is the length of the log entry (its format byte, then CBOR) `calimero-node` writes for a call, tick or `init` (pinned by the node's `the_host_cores_entry_size_is_the_logs`), with `MAX_ENTRY_BYTES`; the SDK's harness refuses a run over it as the node does. It leaves out a delivery's source fields and the marks of files, published outputs and compute starts.

### Storage

How a read sees the run's own writes:

```mermaid
flowchart TB
    get["storage_get(key)"] --> ov{"overlay has<br/>a write?"}
    ov -- "yes (newest version)" --> val["value, or none if deleted"]
    ov -- no --> sv[("StateView<br/>committed at applied_index")]
    open["range_open at overlay seq = s"] --> cur["Cursor: per key, newest overlay<br/>version written at or before s,<br/>else the StateView"]
```

- Keys are stored as `stored_key(GENERATION, key)` (8-byte big-endian generation ‖ key); `Write.key` in the diff carries the prefix, keys returned to the guest do not. Keys are at most `MAX_KEY_BYTES` (1 KiB, before the prefix): `storage_get/put/delete/add` and `range_open` bounds over it are `HostDenied`.
- `storage_add` reads the current value host-side; it must be a shortest-form CBOR integer (absent = 0); the sum is stored in the same encoding; an overflow or a non-integer is `HostDenied`.
- A cursor reads the state as of `range_open`: the committed state plus the run's writes made before it opened. The overlay stamps every write with a run sequence number and keeps each key's versions (bounded by `MAX_WRITES`); a cursor uses, per key, the newest version at or before its opening sequence, else the `StateView`. `storage_get` and the diff use the newest version. A scan that moves records ahead of itself therefore never meets them again.
- Ranges are lazy and hold no iterator between batches: every `range_next` re-ranges the `StateView` (forward from `last ‖ 0x00`, reverse up to `last`) and the overlay from the last returned key, reading one committed entry ahead (at most `max + 1` entries held); a batch is capped at `MAX_RANGE_BATCH` (1,000) entries and, past its first entry, `MAX_RANGE_BATCH_BYTES` (4 MiB) of keys and values, so a shorter batch is not the end (only an empty one is). At most `MAX_OPEN_CURSORS` (1,024) at once. Regressions: `a_range_batch_stops_at_its_byte_cap_and_the_next_carries_on`, `an_entry_past_the_byte_cap_comes_back_alone`.
- `rebuild.*` is refused (migrations are not enabled).

### Run limits

- At most `MAX_WRITES` (10,000) writes per run; a refused write is not counted.
- Values have no separate cap: `MAX_RUN_BYTES` (1 MiB) bounds what one run writes, counted at each host call (key + value of every `put` and `add`, the key of every `delete`, each overwrite again, the name, data and audience strings (every account, the team or org id) of every event, and the app, method and args of every `xcall_send` and `start_action`); the call that would pass it is refused before the bytes are kept (the canonical ABI's lift of one argument, bounded by guest memory, is transient), so the overlay and the events never hold more. The executor still checks the encoded entry against 1 MiB.
- Run limits are soft: `storage_put`, `storage_delete` and `storage_add` answer `Result<Result<(), RunLimit>, HostDenied>`, the inner `RunLimit { limit: RunLimitKind::{Writes, Bytes}, max, attempted }` for the write past `MAX_WRITES` (`attempted` its number) or `MAX_RUN_BYTES` (`attempted` the run's bytes with it), nothing of it kept or counted; the engine answers it to WIT `put-checked`/`delete-checked`/`add-checked` (0.5.7) as `limit-exceeded`, and to the older trapping `put`/`delete`/`add` as the trap they always got (`RunLimit::denied`: `TOO_MANY_WRITES`, `ENTRY_TOO_LARGE`). `emit`, `xcall_send` and `start_action` past `MAX_RUN_BYTES` answer their soft string, `RunLimit`'s `Display` (`entry too large: the run would write <n> bytes, over 1048576`). The answer depends only on the run's own calls, so it is the same on every node. Policy refusals stay `HostDenied`.

### Host fuel

The guest pays for its own instructions; a host call pays for the work it makes the host do (`fuel.rs`, always on, 1 fuel ≈ 1 ns; [What host work costs](https://calimero-network.github.io/core/protocol/limits/#what-host-work-costs)).

| Charge | Fuel | When |
|--------|------|------|
| `FUEL_HOST_CALL` | 1,000 | every host call, taken by the engine as it starts; a cursor's, reader's or writer's drop owes it itself (drops are not wrapped) |
| `FUEL_PER_BYTE` | 1 | each byte handed in (owed first, before any check, so a refused or denied call pays too) and each byte moved back |
| `FUEL_STATE_ACCESS` | 1,000 | each storage access, range open and range batch |
| `FUEL_PER_RANGE_ENTRY` | 200 | each entry a batch returns |
| `FUEL_SEARCH_QUERY` + `FUEL_PER_SEARCH_MATCH`·total + `FUEL_PER_SEARCH_HIT`·hits + `FUEL_PER_SEARCH_BYTE`·hit bytes | 4,000 + 14 + 10,500 + 70 | a search that runs (the `crates/search/bench` fit) |

The core adds to what the run owes; the engine takes it with `take_host_fuel()` as each call returns and ends the run out of fuel when it cannot pay. A write refused with a soft `RunLimit` pays for its bytes too. Regressions: `a_read_owes_what_the_fuel_table_says`, `refused_and_denied_calls_owe_for_the_bytes_they_were_handed`, `writes_refused_with_a_run_limit_owe_for_the_bytes_they_were_handed`.

### Context, ids, time and randomness

- `unique_id()` is `"<id_term>.<id_seq>.<n>"`: `Invocation.id_term` is the leader's Raft term while it runs the call, `id_seq` the leader's per-term execution counter (assigned by the executor, incremented for every execution including re-runs, never repeated within a term), `n` counts from 0 per run. The log index is not used: it is assigned only at proposal, so two runs on the same base could share it.
- Logged invocations draw randomness from ChaCha20 seeded with `Invocation.seed` and see `entry_ts_ms` on both clocks; views and plain actions use the node's CSPRNG; plain actions see the real clock rounded to the second; a compute run is seeded and sees `entry_ts_ms` ([Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness)).
- `with_via(Some(app))` names the app a person's call came through (`context.via`): only on a delivery or a view whose caller is an account or an API key, else `InvalidInvocation::ViaOutsideXcall`.
- `grant_scope` answers the directory's scope of the caller's grant (a person's only).

### Events

`emit` returns the WIT `result<_, string>` inside `Ok`; a policy refusal is the outer `HostDenied`. Soft errors leave no event recorded:

| Soft error | Text | When |
|------------|------|------|
| `EMIT_TOO_MANY` | "too many events" | more than `MAX_EVENTS` (1,000) per run |
| `EMIT_NAME_TOO_LONG` | "event name too long" | name over `MAX_EVENT_NAME_BYTES` (100) |
| `EMIT_DATA_TOO_LARGE` | "event data too large" | data over `MAX_EVENT_DATA_BYTES` (16 KiB) |
| `EMIT_BAD_AUDIENCE` | "malformed audience" | an empty `accounts` list or account id, or an empty team or org id |
| `EMIT_UNKNOWN_TEAM` | "unknown team" | `Directory::team_exists` is false |
| `EMIT_FOREIGN_ORG` | "audience names another org" | `org-members`/`org-admins` naming an org other than the app's own |
| `EMIT_TOO_MANY_ACCOUNTS` | "too many audience accounts" | an `accounts` audience naming more than `MAX_AUDIENCE_ACCOUNTS` (1,000) |

### Cross-app calls

- **Outbox** (`xcall_send`): queues an `Xcall` on `Outcome::xcalls` (emptied unless `Ok`); soft errors `XCALL_TOO_MANY` (over `MAX_XCALLS`, 100) and `XCALL_BAD_TARGET` (an empty or over-`MAX_XCALL_NAME_BYTES` app or method, a `__` method); app, method and args count toward `MAX_RUN_BYTES`. `MethodAbi::allow_apps` / `allows_app` read `allowApps` (`"*"` = any app). `xcall_send_with_bytes(app, method, args, refs)` (WIT `xcall.send-with-bytes`, 0.6.1, [Bytes in xcalls](https://calimero-network.github.io/core/protocol/xcall/#bytes-in-xcalls)) is `send` with ref ids on `Xcall::refs`: soft errors, in order, `XCALL_TOO_MANY_REFS` (over `MAX_XCALL_REFS`, 16), `XCALL_DUPLICATE_REF`, `NO_SUCH_FILE` (a ref the provider does not hold, one this run made included), then `Files::may_send_to(target)` (default `XCALL_BYTES_REFUSED`; `MemoryFiles::send_to` allows one), then `send`'s own. `bytes_received()` (WIT `bytes.received`) answers `Files::received()` in a delivery and nothing in any other kind.
- **Synchronous** (`xcall.rs`, `core/xcall_ops.rs`): `HostCore::with_xcall_host(Arc<dyn XcallHost>)`. A delivered xcall, `init` and a migration make none, so chains are one hop. Soft errors: a malformed target (`XCALL_BAD_TARGET`), the app itself (`XCALL_SYNC_SELF`), more than `MAX_SYNC_XCALLS` (16) per run (`XCALL_SYNC_TOO_MANY`), args over `MAX_SYNC_XCALL_ARGS_BYTES`, an answer over `MAX_SYNC_XCALL_RESULT_BYTES`, and the host's own failure.
- A call's key is `sync_xcall_key(host.key(), app, method, args, occurrence)` (`xc:` + hex SHA-256 of length-prefixed parts; the occurrence counts identical (app, method, args hash) calls in the run), so a re-run of the caller replays the target's answer.
- `xcall_batch(&[XcallRequest])` (WIT `xcall.batch`): the same per-request checks and soft errors, in place; `HostDenied` for a batch where views are refused, or with a call where calls are; each request that passes counts, and a batch that would pass `MAX_SYNC_XCALLS` answers `XCALL_SYNC_TOO_MANY` for all of them and counts none; calls are keyed in list order with the same occurrence counter, so a batch is keyed as the same xcalls one after another; the passing ones go to `XcallHost::batch(&[SyncXcall])` together (default: one after another; the node's runs them at once), answers bounded as `call`'s; an empty batch answers nothing.

### Actions and outbound HTTP

- `start_action` queues an `ActionStart` (key `a.<term>.<seq>.<n>` from the run's unique ids, at most `MAX_STARTED_ACTIONS`) on `Outcome::actions`, emptied unless `Ok`.
- In a plain action with `HostCore::with_action(Arc<dyn ActionHost>)`: `action_key`, `action_view`, `action_call` (at most `MAX_ACTION_SUBCALLS` per run; a `__` method is the soft `ACTION_RESERVED_METHOD`; each call's key is `subcall_key(action key, method, args, occurrence)`, the occurrence counting identical (method, args hash) calls in the run). Storage stays off in actions.
- `action_usage(unit, amount)` (WIT `action.usage`) adds to the app's `UnitMeter`, which the node hands a run with `HostCore::with_units` and keeps across runs. Soft errors: `USAGE_BAD_UNIT` (a unit outside 1 to `MAX_USAGE_UNIT_BYTES` of `[a-z0-9_:./-]`), `USAGE_TOO_MANY_UNITS` (a new unit past `MAX_USAGE_UNITS`, 32, per meter; a known one still adds) and `USAGE_NOT_METERED` (no meter: a node below the cluster version that brings it). Counts saturate. Regression: `only_a_plain_action_reports_usage`.
- `http_send` ([Outbound HTTP from component calls](https://calimero-network.github.io/core/protocol/execution/#outbound-http-from-component-calls)) through `HostCore::with_http(Arc<dyn HttpHost>)`, at most `MAX_HTTP_REQUESTS` and `MAX_HTTP_BODY_BYTES`; a logged run records each exchange (`HttpExchange::record`, bodies cut to `MAX_RECORDED_BODY_BYTES` with their lengths) on `Outcome::http`, kept whatever the status.
- `Budget::action(wall_secs)`: the action's wall clock, fuel and memory a call's. `MethodKind::Action { wall_secs }` (`"action"`, with `"action": { "wallSecs" }` in `1..=MAX_ACTION_WALL_SECS` (300), default `DEFAULT_ACTION_WALL_SECS` (10), refused on any other kind) and `MethodAbi::action_only` (`allowAction`) come from the ABI.

### The deadline

`HostCore::with_deadline(Instant)` (the node passes `now + budget.wall_clock`, the same instant it hands its waiting hosts). Every host call that may block (`http_send`, `xcall_call`, `xcall_view`, `xcall_batch`, `action_view`, `action_call`, all through `blocking`) is refused `HostDenied(WALL_CLOCK_EXCEEDED)` once the deadline has passed and answers the same when it returns past it; `finish` then answers `Trap(Timeout, WALL_CLOCK_EXCEEDED)` whatever status the engine reports, the outcome an overrun in the guest's own code gets, and keeps no diff, events or exchange of it. No deadline set: hosts wait as long as they do. `WALL_CLOCK_EXCEEDED` lives here (the engine re-exports it). Test: `a_host_call_past_the_runs_deadline_ends_it_timed_out`.

### Blobs

- `HostCore::with_blobs(Arc<dyn BlobHost>)` gives a run the node's record of the app's blobs. `info` of an unknown or malformed id is `None`; `grant` refuses an unknown blob and a TTL outside 1..=`MAX_GRANT_TTL_SECS` (86,400) and expires at `wall_ms() + ttl`.
- `storage_put` refuses (`HostDenied("unknown blob")`) a value holding a `BlobRef` (CBOR tag `BLOB_REF_TAG` = 0xCA1B around 32 bytes, found by `blob_refs`) to a blob the app does not hold, a file it does not hold, or a blob this run did not publish; the node counts the references at apply.
- `BlobHost::published(id)` marks a published blob, and `blobs_grant` of one is `HostDenied` outside a logged write, so the log records who shared it.

### Crypto

- `HostCore::with_mac_key(key)` gives a run the app's key (the node derives it from the cluster key and the app id); `crypto_sign` and `crypto_verify` are HMAC-SHA256 (`ring`, verified in constant time) in every kind but a migration, `HostDenied` in a compute run and without a key.
- Data over `MAX_CRYPTO_DATA_BYTES` (64 KiB) is the soft `CRYPTO_DATA_TOO_LARGE`, and both pay fuel for the bytes they were handed first.

### Search

`HostCore::with_search(Arc<dyn SearchHost>)`. A limit outside 1..=`MAX_SEARCH_LIMIT` (100), a query over `MAX_SEARCH_QUERY_BYTES` (256), the host's own refusal and a search past `MAX_SEARCHES_PER_RUN` (32, `SEARCH_TOO_MANY`) are the WIT result's error. The count is per request, a `SearchBudget` shared by clones: `with_search_budget` gives a run its request's (the node passes a sync `xcall_view` target its caller's, and a view forwarded to a peer takes the rest as `searchesLeft`), `search_budget()` hands it on; the default is a fresh one. Regression: `searches_are_capped_per_run_and_owe_fuel`. `Abi::search` is `state.search` (table to fields; empty tables left out; a non-string field is `BadAbi`).

### Files

Files are sealed blobs written by runs ([Files of component apps](https://calimero-network.github.io/core/protocol/blobs/#files-of-component-apps)). `HostCore::with_files(Arc<dyn Files>)` sets the provider. A file's contents are readable only inside a compute run, and through `bytes_open` (below).

| Limit | Value | Past it |
|-------|-------|---------|
| `MAX_OPEN_FILES` | 16 readers and writers | soft `"too many open files"` |
| `MAX_FILE_BYTES` | 2 GiB plaintext per file | soft `"file too large"` (matters to a compute run; a logged run meets the run cap first) |
| `MAX_RUN_FILE_BYTES` | 64 MiB per logged run (the node holds its new bytes in memory until its entry is proposed) | soft `"run wrote too much"`; a refused write is not counted |
| `MAX_COMPUTE_FILE_BYTES` | 2 GiB per compute run, in place of the above | as above |
| `MAX_READ_CHUNK` | 1 MiB | `max` is clamped to `1..=MAX_READ_CHUNK`, so an empty list always means end of file; a provider answer longer than `max` is truncated and the rest kept for the next read |
| `MAX_NEW_FILES` | 1,000 | soft `"too many new files"` |

- There is no delete: retention follows the `BlobRef`s in state (the node collects a file no state refers to). `blobs_info` answers for a file the provider holds or the run finished (empty `mime`), `blobs_grant` refuses one (`HostDenied`), and `storage_put` accepts a `BlobRef` to one.
- `finish` puts `Outcome::new_files` on the outcome only for status `Ok`; a writer dropped unfinished leaves no file. A file is named by its content, so finishing a file this run already made, or (outside a compute run) one the app holds, adds none.
- An unknown handle is `HostDenied`, and so is running out of handle ids (they are never reused).
- Provider failures (`Files::open` and `create`, a writer's `write` and `finish` fail with `FileError`): in a logged run, `Failed` is the provider's string as a soft error; `Unavailable` (the node cannot serve the bytes now) is a `HostDenied` that `finish` turns into `Trap(Unavailable, FILE_UNAVAILABLE)` so the node does not log the run and retries it. In a compute run every failure ends the run that way. A read that fails with `ReadError::Corrupt` (an altered or truncated file, found at any point including the end of the stream) is `HostDenied(FILE_CORRUPT)` so the guest cannot ignore it.
- A write refused for either cap, a failed provider `write` or a failed `finish` leaves the writer failed, so `finish` never seals a truncated file and the writer answers `"file write failed"` (`FILE_FAILED`), never `"file already finished"`.
- `reader_read` fills to `min(max, remaining)` by looping over the provider, so chunking depends only on the file and `max`; a provider failure met after some bytes is answered by the next read.

**Publishing and sharing** ([Publishing a compute output](https://calimero-network.github.io/core/protocol/blobs/#publishing-a-compute-output), [Export grants](https://calimero-network.github.io/core/protocol/blobs/#export-grants)):

- `compute_publish(id)` asks `Files::publish`, which answers a `PublishedFile { source, id, size, bytes }` for an output of one of the app's done runs, else the soft `NOT_A_RUN_OUTPUT` (the default). Publishing a source twice in a run answers the same id and records one; at most `MAX_PUBLISHED_PER_RUN` (16) per run, then `"too many new files"`; at most `MAX_PUBLISHED_BYTES` (64 MiB) of plaintext, judged from `Files::info` before the bytes are read, then `"run published too much"`. `Outcome::published` carries them only for status `Ok`, and `storage_put` accepts a `BlobRef` to a blob the run published.
- `files_uploader(id)` (the WIT `runs.uploader`) asks `Files::uploader`, which answers the account that uploaded the file, else none.
- `files_grant_export(id, ttl_secs)` (the WIT `runs.grant-export`) answers, in order, the soft `GRANT_TTL` outside 1..=`MAX_EXPORT_GRANT_SECS` (600), `GRANT_NO_HOLDER` for a caller who is no person or API key, `NO_SUCH_FILE` for a file the provider does not hold (a file this run made included), then `Files::grant_export(id, holder, ttl)` with the holder `account:<id>` or `key:<id>` (default: the soft `GRANTS_NOT_DECLARED`).
- `files_create_typed(content_type)` labels a file (1 to `MAX_CONTENT_TYPE_BYTES` printable ASCII, else `BAD_CONTENT_TYPE`).
- `MemoryFiles` (feature `testing`) is an in-memory provider: ids are the hex SHA-256 of the content, kept as one segment per file, and `apply(new_files)` plays the node applying an entry. `mark_output(id)` makes a stored file publishable, `insert_by(bytes, uploader)` stores a file as uploaded, `grant_exports()` plays a release that declares grants (its `grant_export` answers `grant.<holder>.<id>.<ttl>`).
- Byte body: `bytes_body()` (the WIT `bytes.body`) asks `Files::body`, which answers the id of the file the call's request body made (not yet in the app's state), in a `Call` invocation only (none in every other kind, and in compute runs, which do not import `bytes`); `MemoryFiles::insert_body(bytes)` plays a call that carried one. `MethodAbi::accepts_body` is `acceptsBody`, refused on any kind but a call and beside `confirm`; `MethodAbi::public_view` is `publicView`, refused on any kind but a view and beside `confirm`.
- Bytes reads: `bytes_open` (the WIT `bytes.open`) opens a file in a call, a view or a timer (`HostDenied` elsewhere) when `Files::bytes_readable` allows it (default true; the node's says the release declares bytes egress and the owner turned it on, else the soft `EGRESS_OFF` and no byte reaches the guest), and `reader_read` of it then answers the soft `READ_TOO_LARGE` for a `max` over `MAX_READ_CHUNK` and `RUN_READ_TOO_MUCH` once the bytes the run loads from storage, charged with their fuel before each is fetched (`FileRead::next_load`), or a read asking for more than the run has left, would pass `MAX_RUN_READ_BYTES` (64 MiB); a compute run's reads are clamped as before.
- Stream: `bytes_stream(&[StreamPart { id, range }])` (the WIT `bytes.answer-stream`) is `HostDenied` outside a view; a view answers once (`STREAM_TWICE`), at least one part (`STREAM_NO_PARTS`) and at most `MAX_STREAM_PARTS` (1,024, `STREAM_TOO_MANY_PARTS`), each a file the provider holds (`NO_SUCH_FILE`) with a range that is non-empty and inside it (`STREAM_BAD_RANGE`, also for a total that overflows); `Outcome::stream` carries the parts only for status `Ok`.

### Compute runs

([Compute and actions](https://calimero-network.github.io/core/protocol/compute-actions/))

- An `Action` invocation with `Invocation.compute = Some(ComputeCtx { run_id, owner, inputs })` is a compute run; `inputs` are blob ids. A run has no state, `emit`, `xcall`, `unique_id`, `start_action`, network or action host; `files_open` and `files_info` accept only ids in `inputs` (else `HostDenied`). Its outputs are sealed blobs on `Outcome::new_files`; they are retained only if the run's result method stores their ids as `BlobRef`s, where `storage_put` accepts an id the node holds for that entry and refuses any other.
- It sees a constant context: `org` none, `org_role`/`org_role_strict` none, `orgs_of` empty, `in_team` false, `linked`/`unit_of`/`grant_scope` none, `applied_index` 0, `app_owner` = `ComputeCtx.owner` (fixed at the start); the directory is never consulted.
- `compute_run_id`, `compute_inputs` and `compute_progress(percent, step)` back the WIT `job` interface; progress goes to the `Progress` callback set with `with_progress` (percent capped at 100, step cut at `MAX_PROGRESS_STEP_BYTES` = 128 on a character boundary, never logged).
- `finish` turns a result, or an app error whose code and message together are, over `MAX_COMPUTE_RESULT_BYTES` (64 KiB) into `Trap(HostDenied, "result too large")`.

**Starting runs** from a logged write (`compute_start(method, args, inputs)`, `compute_cancel(run)`):

- `with_compute(abi, runs)` gives the core the running bundle's ABI and a `Runs` provider (the app's active runs, asked once per invocation; unreadable records are `HostDenied(RUN_RECORDS_UNREADABLE)`); `with_compute_component(false)` (the node passes whether the running release ships one) makes `start` answer `NO_COMPUTE_COMPONENT` before anything else.
- `start` answers the remaining soft errors in this order: `NOT_A_COMPUTE_METHOD`, `RUN_ARGS_TOO_LARGE` (`MAX_COMPUTE_ARGS_BYTES`, 64 KiB), `RUN_TOO_MANY_INPUTS` (`MAX_RUN_INPUTS`, 64), `RUN_DUPLICATE_INPUT`, `RUN_INPUT_MISSING` (an input must be one of the app's files, which `Files::info` knows: not a plain blob, not an unknown id, not a file this run finished), `RUN_INPUTS_TOO_LARGE` (declared plaintext over `MAX_RUN_INPUT_BYTES`, 2 GiB); then an active or already started run with the same (method, SHA-256 of args, inputs in order), not being cancelled, answers its id and records nothing; then `RUN_TOO_MANY_STARTS` (`MAX_STARTS_PER_RUN`, 16) and `RUN_TOO_MANY_ACTIVE` (`MAX_ACTIVE_RUNS`, 64, active plus this run's starts). A new run's id is `unique_id()`.
- `cancel` needs an active run (`NO_ACTIVE_RUN`; a run started in the same invocation is not active) and is recorded once.
- `Outcome::compute_starts` (`StartedRun`: run, method, args, inputs with size and SHA-256, the ABI's `ComputeCaps`) and `compute_cancels` are kept only for status `Ok`.

### The ABI

- `Abi::from_json` requires `abiVersion` in `SUPPORTED_ABI_VERSIONS` (`[1]`; missing is `MissingAbiVersion`, unsupported is `UnsupportedAbiVersion`), ignores unknown keys at the top level and per method, and refuses a known key with a wrongly shaped value (`BadAbi`).
- `"kind": "compute"` with `"compute": { fuel, memoryMib, wallSecs, result }` is `MethodKind::Compute(ComputeCaps)`; `computeResult` is `MethodAbi::compute_result` (call methods only). `from_json` refuses caps outside `1..=MAX_COMPUTE_FUEL` (10^12), 4,096 MiB, 900 s, a missing fuel or result, a `result` that is not a `computeResult` method of the same ABI (not checked for a compute component's ABI, `"world": "calimero:app/compute@0.6.1"`, which lists compute methods only and refuses any other kind), and `compute` on another kind; `Budget::compute(&caps)` is the run's budget.
- `subscribable` is `MethodAbi::subscribable`, refused on anything but a view; `watchIntervalMs` is `MethodAbi::watch_interval`, refused outside `MIN_WATCH_INTERVAL`..=`MAX_WATCH_INTERVAL` (250 ms–10 s) and on non-subscribable methods. A timer needs `every` (`"<n>s"`, `"<n>m"`, `"<n>h"`), which every other kind refuses.

### Live views

`HostCore::with_read_set()` records what a view reads into `Outcome::read_set` (`ReadSet`, stored keys), so the node re-runs a watched view only when an applied entry may change its answer:

- every key `storage_get` asks for, each cursor's range cut after the last key it returned (the whole range once a batch comes back empty), and a `search_query` table's whole record range;
- an xcall view (or batch) makes the set unbounded, as does passing `MAX_READ_SET_KEYS` (4,096), `MAX_READ_SET_RANGES` (64) or `MAX_READ_SET_BYTES` (256 KiB); an unbounded set touches every write; `ReadSet::touches(diff)` tells whether a diff lands in it;
- a read of the system log is recorded as the fact it read (`SystemRead`: `App` for `app_owner`, `linked`, `unit_of` and `org`; `Role(account)` for `org_role`; `OrgsOf(account)`; `Team { account, team }` for `in_team`; `Grant(account)` for `grant_scope`), at most `MAX_SYSTEM_READS` (64) before the set reads "anything in the system" (`system_reads()` is `None`);
- `blobs_info`, `files_info` and `files_uploader` set `reads_blobs`; the clock (`wall_ms`, `monotonic_ns`, which a view sees as its entry's timestamp) and `applied_index` set `reads_clock`; `caller`, `via` and `grant_scope` set `reads_caller` (the node shares a view's answer across callers only when it is unset).

## Verify

```bash
cargo test -p calimero-app-host
cargo clippy -p calimero-app-host --all-targets -- -D warnings
```

One area alone: `cargo test -p calimero-app-host --test it storage::`.
