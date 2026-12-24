# calimero-app-engine-wasmtime - the wasmtime engine for `calimero:app`

## Package Identity

- **Crate**: `calimero-app-engine-wasmtime` (`publish = false`).
- **Dependencies that matter**: wasmtime 51 (features: component-model, cranelift, parallel-compilation, pooling-allocator, runtime, std), wasmtime-wasi 51 (`p2`), wasmparser (memory count), ring (artifact MAC), subtle (its constant-time compare). wasmtime-wasi-http is **not** linked (see [WASI and HTTP](#wasi-and-http)).
- **Implements**: `calimero_app_host::Engine` (`prepare`, `invoke`). The host core (`calimero-app-host`) owns the semantics of every host call; this crate wires them to wasmtime and enforces the limits.
- **Docs**: [One run](https://calimero-network.github.io/core/protocol/execution/#one-run), [What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run), [Limits](https://calimero-network.github.io/core/protocol/limits/), [The job node](https://calimero-network.github.io/core/protocol/compute-actions/#the-job-node).
- **Used by**: `crates/node` (one replica engine and one compute engine per node), `crates/meroctl/compute` (`meroctl local compute run`), `crates/sdk`'s testing harness, `apps/compute-redact`'s tests.

## The big picture

One `WasmtimeEngine` per **world** serves every app of that world. A node holds two:

```text
                       ┌───────────────────────── calimero-node ─────────────────────────┐
                       │                                                                 │
  replica (Raft apply, │   WasmtimeEngine::new(cache_dir, cache_key)     World::App      │
  views, actions)  ────┼──►  pooling allocator, 256 slots × (4 GiB + 32 MiB guard)       │
                       │     authenticated disk cache of compiled components             │
                       │     links calimero:app/app + WASI + wasi:http                   │
                       │                                                                 │
  job node (compute ───┼──►  WasmtimeEngine::for_compute()                 World::Compute│
  runs)                │     on-demand instances, NaN canonicalization, up to 4 GiB      │
                       │     no disk cache                                               │
                       │     links calimero:app/compute (types, files, job) + WASI       │
                       └─────────────────────────────────────────────────────────────────┘
```

A component prepared for one world is refused by the other: an app component fails a compute engine's `prepare` with `ForbiddenImport` (and vice versa), and an ABI naming the other world fails with `BadAbi`.

### From bytes to outcome

```text
 component bytes
      │
      ▼  Engine::prepare(bundle_hash, component)              (engine.rs)
 ┌─────────────────────────────────────────────────────────────────────────┐
 │ abi_of: imports::check ─► read ABI ─► ABI world = engine world?         │
 │         ─► Abi::from_json ─► imports::check_memories (≤ MAX_MEMORIES)   │
 │ compile: cache.load_or_compile (replica) or Component::new (compute)    │
 │ link:    linker.instantiate_pre ─► AppPre / ComputePre (Pre::link)      │
 └─────────────────────────────────────────────────────────────────────────┘
      │  Prepared { hash, abi, inner }
      ▼  Engine::invoke(prepared, host_core, budget)          (invoke.rs)
 ┌──────────┐   ┌─────────────┐   ┌────────────────────┐   ┌──────────────┐
 │  Store   │──►│ Instantiate │──►│ Call handle / run  │──►│   Finish     │
 │ new store│   │ from the    │   │ guest code + host  │   │ settle fuel, │
 │ limiter, │   │ pre-linked  │   │ calls, each paying │   │ drain logs,  │
 │ deadline,│   │ component   │   │ fuel (fuel.rs)     │   │ classify,    │
 │ fuel     │   │             │   │                    │   │ host.finish  │
 └──────────┘   └─────────────┘   └────────────────────┘   └──────────────┘
      │
      ▼
 Outcome { status, result, diff, events, usage, logs, ... }
```

Each of the four boxes is a `RunPhase`; `observe_phases` is told how long each took (the node's `calimero_wasm_run_phase_seconds`). Every call gets a **fresh store**, so nothing a guest leaves in memory or globals reaches the next caller (`isolation::globals_do_not_survive_calls`).

### How a host call reaches the host core

```text
 guest ──import──► charged wrapper (fuel.rs, `charged!`) ──► generated Host trait impl ──► HostCore
                   │ pay FUEL_HOST_CALL                      (bindings.rs / compute.rs /
                   │ run the call                              wasi.rs / http.rs)
                   │ pay HostCore::take_host_fuel()
                   └ cannot pay ─► Trap::OutOfFuel at this call
```

`bindgen!` links the plain functions first; `fuel::charge_calls` then **shadows** each one that does work with a charged wrapper (`Linker::allow_shadowing`).

## Module map

| file | responsibility |
|---|---|
| `src/lib.rs` | crate docs, module list, public re-exports, the per-store limits (`MAX_*`, `EPOCH_TICK`), `World` |
| `src/engine.rs` | `WasmtimeEngine`: building each world's engine (pool with fallback), `prepare`, `abi_of`, `sweep_cache`, `compiles`, the epoch ticker thread |
| `src/config.rs` | the wasmtime `Config` every engine shares (fuel, epochs, stack, pinned feature set), the compute config, the pooling allocator and its sizes (`SLOT_RESERVATION_BYTES`, keep-resident, decommit batch) |
| `src/imports.rs` | which imports a world accepts (older patches included) and the defined-memory count; unit tests in `src/imports/tests.rs` |
| `src/invoke.rs` | one run: `run`, `invoke_cancellable`, `observe_phases`, `instantiate_only`, the deadline, fuel settlement, status mapping, timer args, `Pre` / `Instance` over both worlds |
| `src/store.rs` | `StoreData` (host core, resource table, WASI context, limiter) and `Limits` (the `ResourceLimiter` that traps instead of failing `memory.grow`) |
| `src/bindings.rs` | `bindgen!` over `../app-wit/wit` for `calimero:app/app`, each interface mapped one-to-one onto `HostCore`; its `charge_calls` / `charge_files` |
| `src/compute.rs` | `bindgen!` for `calimero:app/compute` (reuses `types` and `files` from `bindings.rs`, adds `job`) |
| `src/wasi.rs` | WASI wiring: clocks, randomness, stdout/stderr into the app log (`LogPipe`, `LogBuffer`), the shared ready pollable |
| `src/http.rs` | `wasi:http/types` and `outgoing-handler` over bounded in-memory bodies |
| `src/fuel.rs` | `begin`, `pay`, `settle`, the `charged!` macro, and the per-byte stream wrappers |
| `src/errors.rs` | how a failed run becomes one `TrapKind` (`classify`), the engine's own error types and details; unit tests in `src/errors/tests.rs` |
| `src/cache.rs` | the authenticated on-disk artifact cache and its sweep (`CacheSweep`) |
| `src/run.rs` | the compute-run setup a job node and `meroctl local compute run` share (`run_compute`, `ComputeRun`, `ending_of`, `measure`) |

## Contract

### Imports and the ABI

- A component may import exactly `allowed_imports()` (app world) or `compute_allowed_imports()` (compute world), plus `stubbed_imports()`, from `calimero-app-wit`.
- An older patch of a listed interface is accepted too: any `wasi:*` at `0.2.z` (z ≤ 12; Rust std imports the stubs at 0.2.9) and any `calimero:app/*` at `1.1.z` (z ≤ the current patch), so an app built before a patch keeps installing and running; wasmtime links by semver within the minor. `calimero:app/*` at `1.0.z` (z ≤ 8) links too, except `rebuild`, which the 1.1 minor changed: `ForbiddenImport`. A component of an earlier version (`0.y.z`, the release candidates') is refused.
- `wasi:random/insecure` and everything else: `ForbiddenImport`. Then `NoAbi` or `BadAbi`.
- The ABI's `world` must name the engine's world. `calimero_app_wit::names_compute_world` takes the compute world at any 1.1 patch up to this one or any 1.0 patch, so a compute component built before a patch bump still prepares on a job node after the upgrade; one that names the earlier minor (`calimero:app/compute@0.7.0`) is refused.
- More than `MAX_MEMORIES` defined memories: `Compile`, before anything is compiled.
- `abi_of(component)` makes every one of these checks and returns the ABI **without compiling**: the node reads a compute component's methods and caps with it (`caps_of_component`; test `compute::abi_of_reads_a_compute_components_abi_without_compiling_it`).

### Per-run limits

| limit | value | enforced by |
|---|---|---|
| fuel | `budget.fuel`, host calls included | wasmtime fuel + `fuel.rs` |
| wall clock | `ceil(budget.wall_clock / EPOCH_TICK)` ticks (10 ms ticks) | epoch deadline; the host core's own deadline for a host call that waits (`HostCore::with_deadline`) |
| linear memory | `min(budget.memory_pages, 1,024)` pages (64 MiB); 65,536 pages (4 GiB) on a compute engine | `Limits` (store limiter) |
| wasm stack | `MAX_WASM_STACK` = 200 KiB | wasmtime |
| table elements | `MAX_TABLE_ELEMENTS` = 100,000 | `Limits` |
| core instances | `MAX_INSTANCES` = 20 (a wasip2 component holds several) | `Limits` |
| memories / tables | `MAX_MEMORIES` = 1, `MAX_TABLES` = 2 (measured: Rust wasip2 and componentize-js 0.23 guests each define 1 memory and 2 tables) | `prepare` and `Limits` |
| host resources | `MAX_RESOURCES` = 4,096 entries in the store's `ResourceTable` | `ResourceTable::set_max_capacity` |
| random bytes per call | `MAX_RANDOM_BYTES_PER_CALL` = 1 MiB (in `calimero-app-wit`) | `wasi.rs`, before allocating |

### The instance pool (replica engine)

- 256 component instance slots. Each holds up to 64 MiB of memory but **reserves 4 GiB of address space plus a 32 MiB guard** (`SLOT_RESERVATION_BYTES`), so compiled guest code carries no bounds check on a load or store. That is about 1 TiB of virtual space for the pool, `PROT_NONE` and uncommitted, so RSS and overcommit are unchanged. `benches/guest_memory.rs`: memory-bound guest code 29-47% faster than with a 64 MiB reservation, an empty call within noise.
- A host that cannot reserve that (`RLIMIT_AS`, a small virtual address space) gets 64 MiB slots with bounds checks and a warning; `memory_reservation()` says which (test `an_engine_without_the_address_space_falls_back_to_bounds_checked_slots`, its own binary `tests/address_space.rs` because the limit holds for the whole process).
- A slot is reset for reuse by scanning the pages a run dirtied (`PAGEMAP_SCAN`, Linux 6.7+, `Auto` elsewhere) and writing back the first `POOL_KEEP_RESIDENT_BYTES` (1 MiB) in place; tables up to 64 KiB likewise; decommits batched by 16. `benches/guest_memory.rs` `noop` (the fixed cost of a call): 18-22 µs before, 9-12 µs after; compute-bound calls unchanged; at most 1 MiB more resident per warm slot (RSS after one call of each bench method 17.9 MiB before, 31 MiB after). Keeping memory resident without the scan was slower (51 µs).

### Host fuel

Always on (`fuel.rs`). Every host function that does work is linked through a wrapper holding the store (`charged!`): every `calimero:app` function of both worlds, `wasi:random`, `wasi:io/streams` writes, splices and reads, and `wasi:http` `handle`.

1. Before the call: ask `HostCore::begin_call` (a stream call asks `begin_heavy_call`), which ends an attempt whose time is up, then take `FUEL_HOST_CALL` (`set_fuel`). Stream writes also pay per byte they are handed.
2. After the call: take what `HostCore::take_host_fuel()` says it owes (bytes handed over, results). Stream reads pay per byte returned. stdout and stderr pay per byte even once the log is full and the bytes are dropped; `wasi:http` bodies pay per byte.
3. A run that cannot pay ends `Trap::OutOfFuel` at that call, so the guest never runs on fuel its host calls already owe. A charge that runs out wins over the call's own denial.

Resource drops are not wrapped: what they owe is paid at the next call or when the run ends (`OutOfFuel` if it cannot be), and `Usage.fuel` counts it.

A run the epoch stopped (`Trap::Interrupt` from its deadline, or `Cancelled` from the cancel flag) reports its whole `budget.fuel` as `Usage.fuel` (`settle_fuel`, `stopped_by_epoch`): wasmtime keeps the fuel a function burns in a local and does not write it back to the store before the epoch handler traps, so `get_fuel` would show what the store held at the last host call or entry. Test: `limits::a_loop_the_epoch_stops_reports_its_whole_fuel_budget`.

Tests (`tests/engine/host_fuel.rs`, guest `tests/guests/host_work`): `reading_megabytes_of_state_costs_fuel`, `a_component_importing_search_links_and_every_query_answers_it_moved`, `a_read_costs_what_the_fuel_table_says`, `a_guest_cannot_spend_fuel_its_host_calls_already_owe`, `refused_xcall_arguments_cost_fuel`, `stdout_costs_fuel_after_the_log_is_full`, `an_attempt_ends_at_a_late_or_a_waiting_host_call`, `an_attempt_on_an_async_worker_ends_before_a_call_that_waits`, `the_last_calls_of_jobs_and_files_are_charged_too`.

wasmtime-wasi's other calls that wait on the tokio runtime (`poll`, `ready`, `block`, `blocking-flush`, `blocking-skip`, `create-udp-socket`) panic on an async worker, so `keep_attempts_from_waiting` shadows them to end an attempt first; they cost no fuel. Dropping a stream is shadowed too, to not wait: no stream here has work to cancel.

### Status mapping

Trap details are fixed texts or trap codes, never guest data (`errors.rs`, `classify`).

| what happened | status | detail |
|---|---|---|
| guest returned `Err(app-error)` | `AppError` | the guest's code and message |
| `Trap::OutOfFuel`, or host fuel owed at the end that the run cannot pay | `Trap(OutOfFuel)` | trap code |
| `Trap::Interrupt` (epoch deadline), or the host core's deadline passed in a host call | `Trap(Timeout)` | `WALL_CLOCK_EXCEEDED` (`"wall clock exceeded"`, from `calimero-app-host`) |
| `cancel` set (`invoke_cancellable`) | `Trap(Cancelled)` | `CANCELLED` (`"cancelled"`) |
| memory or table growth the limiter refused (it traps instead of failing `memory.grow`) | `Trap(OutOfMemory)` | `"memory or table limit reached"` |
| instance, memory or table count over the limit at instantiation | `Trap(OutOfMemory)` | `"instance, memory or table count limit"` |
| `Trap::StackOverflow` | `Trap(StackOverflow)` | trap code |
| `HostDenied`, or a full resource table | `Trap(HostDenied)` | the refusal |
| instance pool exhausted | `Trap(Unavailable)` | `"instance pool exhausted"` |
| OS allocation failure while instantiating | `Trap(Unavailable)` | `"instance allocation failed"` |
| a `memory.grow` the OS refused after the limiter allowed it (`memory_grow_failed`) | `Trap(Unavailable)` | `"memory allocation failed"` |
| `exit`, any other trap, a host panic (caught with `catch_unwind`) | `Trap(Fault)` | fixed text or trap code |

`Unavailable` is node load, not the guest's fault: not logged, retryable with the same key.

### WASI and HTTP

- **Clocks**: wall clock = `HostCore::wall_ms`, monotonic = `HostCore::monotonic_ns`, both fixed for the run. `subscribe-*` pollables are ready at once, so a guest sleep never blocks a node thread.
- **Randomness**: `random` and `random/insecure-seed` (the seed of every std `HashMap`) draw from the host core's seeded RNG, so a seeded run iterates a `HashMap` alike on every retry. A `get-random-bytes` request over `MAX_RANDOM_BYTES_PER_CALL` is refused `HostDenied` before anything is allocated (the SDK asks in pieces of that size).
- **stdout / stderr**: lines go to `HostCore::log` (buffer capped just over `MAX_LOG_BYTES`; a full log drops bytes, never fails the guest). The host core keeps them only when made `with_logs(true)` (`ComputeRun::keep_logs` for a compute run: `meroctl local compute run` sets it, a job node never does). Tests `stdout_and_stderr_lines_go_to_the_log`, `stdout_and_stderr_lines_are_dropped_unless_the_host_keeps_logs`.
- wasmtime-wasi's blocking pipe write enters the current tokio runtime, so a module that writes must run off any runtime thread: a job node runs it on its own OS thread, `meroctl local compute run` on a scoped thread.
- **Everything else**: environment, args, cwd and stdin empty; no terminals; no preopens, so no file descriptor exists; `exit` traps; `wasi:sockets` with TCP, UDP and name lookups denied (`StoreData::new`), so creating a socket fails `access-denied` before the host opens one and a lookup fails. Nothing reaches the OS. Tests `stubbed_imports_refuse`, `a_component_importing_sockets_installs_and_every_socket_call_is_refused`.
- **`wasi:http`** (`http.rs`): fields, outgoing requests and bodies, request options, futures and incoming responses and bodies, over bounded in-memory buffers (`MemoryOutputPipe` / `MemoryInputPipe` of `MAX_HTTP_BODY_BYTES`; a write past it fails the stream, never blocks; every pollable is ready at once; at most `MAX_HEADERS` header entries), so no guest can park a node thread past its deadline. `outgoing-handler.handle` hands the request to `HostCore::http_send`, which traps `HostDenied` in views, `init` and migrations (actions, calls, timers and deliveries send); the response is read whole before `handle` returns. The server side (incoming requests, outgoing responses, response-outparam) traps. wasmtime-wasi-http is not linked because its undrained body streams block a node thread past the epoch deadline (test `http::an_undrained_http_body_cannot_wedge_a_node_thread`).

### Timer ticks

For an invocation with `timer: Some(tick)` the guest's `args` are `{"scheduled":"<ms>","previous":"<ms>"|null}` (decimal strings), built from `Invocation::timer`; the invocation's own `args` are ignored. The SDK's generated `handle` reads them into `env::timer()` (the world has no timer import).

### The disk cache (replica engine only)

```text
 cache_dir/
   <sha256(component)>-wasmtime51-<config hash>.cwasm        compiled artifact
   <sha256(component)>-wasmtime51-<config hash>.cwasm.mac    HMAC-SHA256(cache_key, domain ‖ file name ‖ 0 ‖ bytes)
```

- **Load**: read the artifact into memory, verify its MAC (constant-time compare, `subtle`), and deserialize only those bytes. A mismatch or error recompiles and rewrites both files (temp file + rename).
- **Why a MAC**: a party that can write the cache directory but lacks the key can neither forge an artifact nor move a valid one under another component's name. The caller derives `cache_key` from the node's storage key (node: HMAC(K_r, "calimero.components.v1")). Tests: `cache::tampered_cache_is_recompiled`, `cache::an_artifact_rewritten_with_its_check_file_is_not_loaded`, `cache::artifacts_are_only_loaded_under_the_key_they_were_written_with`.
- **Sweep** (`CacheSweep`): `WasmtimeEngine::new` deletes the artifacts (and `.mac` files) of another wasmtime tag or config hash, and temp files a crashed write left. `WasmtimeEngine::sweep_cache(live)` also deletes those of components `live` refuses (by SHA-256), which the node calls with the bundles its apps use (`Node::sweep_component_cache`, every `COMPONENT_CACHE_SWEEP_EVERY`). Only names this cache writes are touched, and only files unmodified for `CACHE_SWEEP_GRACE` (1 hour), so another process sharing the directory keeps what it is writing and a release just installed keeps its artifact until an app is made from it. Deleting a file another process has open costs it at most a recompile (a load reads the whole artifact before its check). Tests: `cache::a_new_engine_deletes_artifacts_of_another_wasmtime_or_config`, `cache::sweeping_keeps_the_artifacts_of_live_components_only`, `cache::a_compute_engine_sweeps_nothing`.
- `WasmtimeEngine::compiles()` counts compilations; a cache hit is not one.

### The compute engine (job nodes)

- `WasmtimeEngine::for_compute()` links `types`, `files`, `job` and WASI (no state, xcall or `wasi:http`), checks imports against `compute_allowed_imports()` plus the stubs, prepares a `ComputePre` and calls the `run` export.
- On-demand allocation instead of pool slots, `cranelift_nan_canonicalization(true)` (bit-reproducible floats), memory up to 65,536 pages (4 GiB).
- **No disk cache**: prepared components live in memory. A job node holds no key to authenticate a cache, and a cache it could not authenticate would hand native code the host wrote to `Component::deserialize`, so a bundle evicted from `MAX_JOB_BUNDLES` is compiled again when it returns.
- `invoke_cancellable(app, host, budget, cancel)` replaces the epoch deadline with a callback run every tick: `cancel` set ends the run `Trap(Cancelled, CANCELLED)`; the wall budget passing ends it `Trap(Timeout, WALL_CLOCK_EXCEEDED)`.
- The limiter records the peak memory it granted in `Usage.peak_memory` (every engine).
- The `job` WIT interface maps onto `HostCore::compute_*`.
- `run.rs` holds the run setup a job node and `crates/meroctl/compute` share, so the two never drift: `WasmtimeEngine::run_compute(prepared, ComputeRun, files, progress, cancel)` builds the compute `Invocation` (an `Action` with `ComputeCtx`), the `HostCore` with a constant `Directory`, the file provider and progress callback, and the `Budget::compute` of the caps, runs `invoke_cancellable`, and returns the outcome with its `Measured` CPU and wall time (`measure`: thread CPU time on unix). `ending_of(&Status)` maps a status to `Done`, `Failed(Reason)` (`fuel`, `memory`, `trap`, `app-error`, `cancelled`) or `Lost` (`Unavailable` or a wall clock that ran out).
- **Stack depth**: the wasm stack limit counts native stack, whose frames differ between CPUs, so a run at the recursion limit may end `StackOverflow` on one job node and finish on another. Accepted: only a run that hits the limit can differ.

## Where to change things

| you want to… | touch |
|---|---|
| link a new `calimero:app` host function | the WIT in `crates/app-wit`, its `Host` impl in `bindings.rs` (or `compute.rs`), its `charged!` line in the same file's `charge_calls`, and the host core method in `calimero-app-host` |
| change a per-run limit | `lib.rs` (`MAX_*`) or `config.rs` (pool), the table above, and [Limits](https://calimero-network.github.io/core/protocol/limits/) |
| map a new failure to a `TrapKind` | `errors.rs` (`classify`) and its tests in `src/errors/tests.rs` |
| accept or refuse an import | `calimero-app-wit`'s lists; the patch rule in `imports.rs` |
| change what a run measures or reports | `invoke.rs` (`run`, `settle_fuel`, `status_of`) |
| change the cache format | `cache.rs`: raise `MAC_DOMAIN` (old artifacts then fail their check and are recompiled) or `WASMTIME_TAG` (old artifacts are swept at start) |

## Tests

```text
src/imports/tests.rs        which imports each world accepts
src/errors/tests.rs         classify: node-side failures vs the guest's own
tests/common/mod.rs         shared by every test binary and benches/guest_memory.rs:
                            guest(), built(), engine(), TestDirectory, invocation(),
                            host()/host_of()/host_over()/host_in(), assert_ok, assert_trap
tests/engine/main.rs        the `engine` test binary, one module per area:
  fixture.rs                Fixture (replica engine + cache dir, prepare/call/view),
                            budgets, the compute engine and its host cores
  limits.rs  isolation.rs  prepare.rs  files.rs  wasi.rs  http.rs
  cache.rs   compute.rs    host_fuel.rs  at_build.rs
tests/address_space.rs      its own binary: sets RLIMIT_AS for the whole process
tests/compute_fixture.rs    the cluster tests' compute fixture's result method
tests/guests/*              the guest crates (each its own [workspace])
tests/sqlite_guest          SQLite opened by `#[app::at_build]`; its sqlite.rs is the recipe apps copy
```

- Run one area: `cargo test -p calimero-app-engine-wasmtime --test engine cache::`.
- Guests are built with `calimero_app_build::build_in_repo_cache`, so each compiles once and every test process reads the repository's component cache.
- `tests/sqlite_guest` compiles C, so its test is ignored by default and it is not under `tests/guests`: `scripts/test-sqlite-guest.sh` fetches the wasi-sdk and runs it, as CI does.
- The `testing` feature exposes `WasmtimeEngine::with_pool_size` (so a test can exhaust the pool) and `instantiate_only` (instantiating alone: its time and the fuel the component's start code spends), which `benches/run_phases.rs` uses to split the `instantiate` phase.
- Guests worth knowing: `waits` (one WASI call that waits on the runtime per method), `earlier_minor` (built on its own copy of the 1.0.8 `storage`, so it must still install and run) and `earlier_rebuild` (imports 1.0 `rebuild`, which must be refused), `host_work` (host-fuel tests), `crunch` (sort, sieve, matrix multiply: the memory-bound guest of `benches/guest_memory.rs`), `legacy_050` (built against its own copy of the 0.5.0 `types` and `storage` interfaces in `wit/`, so it imports what an app of the earlier minor imports and must be refused), `files` (writes, reads back and hashes a file; `publish` is a call and `peek` a view), `removed_publish` (an app importing the removed `runs.publish`, which must be refused at prepare), `compute_probe` / `probe` (the same probes in each world), `sockets` (a TCP listener and stream, a UDP socket and a name lookup through std, each refused), `insecure_random` (imports `wasi:random/insecure`, which must be refused at prepare).
- Every hand-written ABI includes `"abiVersion": 1`.

### Benches

- `benches/guest_memory.rs`: what a call costs in memory-bound guest code and what the pool costs to create and recycle a slot; prints the engine's start-up time and the process's virtual size and RSS.
- `benches/run_phases.rs`: a run's `store`, `instantiate`, `call` and `finish` (the node's `calimero_wasm_run_phase_seconds`) on the kv fixture and, with `-- --docs <crate dir>`, Confidential Docs. Results in [docs/benchmarking.md](../../docs/benchmarking.md).

## Verify

```bash
cargo test -p calimero-app-engine-wasmtime
cargo clippy -p calimero-app-engine-wasmtime --all-targets -- -D warnings
python3 scripts/check-code-refs.py
```
