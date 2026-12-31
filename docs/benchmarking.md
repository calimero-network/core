# Benchmarking core

Two tiers. A timing result never fails a PR; the storage cost gate does (below). (The
wasmer runtime's scaling guards went with SDK 0.12's runtime crate.)

Write a scaling guard (an ordinary `#[test]` that times one operation at a small
and a large input and asserts the *ratio*, never an absolute time) when a path's
cost depends on state a caller can grow (a collection, a queue, a ring of
records) and the right answer is "linear" or "flat". Build the fixture outside
the timed region, size it so the large run is a few tens of milliseconds, and also
assert the result (counts, order). Pair it with a Criterion sweep over the same
shape in Tier 2.

## Tier 2 - criterion benches (REPORTING ONLY)

    cargo bench -p calimero-log --bench log                         # append + commit, 1 vs 3 nodes; one synced RocksDB write
    cargo bench -p calimero-log --bench heartbeats                  # Raft messages per peer and CPU per message at 1/100/1000 groups
    cargo bench -p calimero-sealed --bench sealed                   # a request sealed vs plain, 1 KiB / 64 KiB / 1 MiB
    cargo bench -p calimero-app-engine-wasmtime --bench guest_memory # memory-bound guest code per call; pool start-up, VmSize and RSS
    cargo bench -p calimero-app-engine-wasmtime --bench run_phases   # a run's store / instantiate / call / finish, kv and Confidential Docs

Criterion compiles benches with release optimisations; never read numbers from a debug build.

`guest_memory` answers what the replica engine's memory reservation costs: with 4 GiB plus a guard per pool slot, cranelift emits no bounds check on a load or store. Before its groups it prints the engine's start-up time and the process's `VmSize`/`VmRSS`. Reference run (4-core Xeon VM, shared): 64 MiB slots then 4 GiB slots, sort 1 Mi u32 48.7 to 25.9 ms, sieve below 8 Mi 84.0 to 59.1 ms, 192x192 matmul 6.73 to 4.11 ms, an empty call 16.9 to 17.6 us (+5%, within run-to-run spread: another run measured 16.7 to 16.6); engine start (median) 1.86 to 1.96 ms; `VmSize` 26.4 to 1034.4 GiB with `VmRSS` 7.9 to 7.6 MiB idle and 17.8 to 18.6 MiB after one call of each.

`run_phases` (not criterion: it prints one table) answers where a run's time goes, by the parts `calimero_wasm_run_phase_seconds` reports, read from the engine's own phase observer. It runs the kv fixture always and Confidential Docs when given its crate (`-- --docs <mdma>/products/confidential-docs/docs`), each workload carried on one app's state, and splits `instantiate`: instantiating alone, the fuel the component's start code spends, and the component's data segments and initial memory. Reference run (4-core VM, shared; master at 0b1a5ab, after the pool reset; Docs built against core 1.0.0-rc.38, 1,000 documents preloaded, median µs per run):

| Workload | store | instantiate | call | finish | total | store + instantiate + finish |
|---|---|---|---|---|---|---|
| kv `set` | 1.6 | 16.5 | 13.4 | 4.2 | 35.7 | 63% |
| kv `get` | 1.6 | 16.2 | 6.8 | 4.2 | 28.9 | 76% |
| Docs `insert1` | 1.9 | 10.5 | 48.6 | 5.9 | 66.9 | 27% |
| Docs `update1` | 1.9 | 10.7 | 61.0 | 5.9 | 79.5 | 23% |
| Docs `whoami` | 1.6 | 9.7 | 5.8 | 4.7 | 21.8 | 73% |
| Docs `find1` | 1.7 | 10.1 | 36.0 | 5.1 | 52.9 | 32% |
| Docs `range` (~14 documents) | 1.8 | 10.5 | 129.5 | 5.7 | 147.5 | 12% |
| Docs `count` | 4.2 | 11.4 | 126.3 | 5.5 | 147.4 | 14% |
| Docs `aggregate` | 5.3 | 18.1 | 485.0 | 9.2 | 517.6 | 6% |
| Docs `find100` | 2.4 | 17.3 | 395.3 | 8.0 | 423.1 | 7% |
| Docs `find100_hashed` (`_id` hashed) | 5.7 | 29.7 | 4,148.1 | 29.1 | 4,212.6 | 2% |

Neither component has a start function, and instantiating runs 52 (kv) and 25 (Docs) instructions of guest code: a Rust wasip2 guest runs its constructors at its first export call, not at instantiation. So `instantiate` (10-16 µs) is the pool slot, the memory image (85 KiB of data segments, 18 initial pages) and linking, not guest start code. Docs is the larger component but instantiates no slower than kv; the per-instance share is about three quarters of the smallest requests and a quarter or less of every other Docs request. The hashed read is ten times the plain one because a policy that hides `_id` orders the answer by the hash, so the page reads, decodes and masks all 1,000 matches instead of 100 (calimero-network/mdma#1086); its 1,000 HMAC-SHA256s in guest code are at most 0.85 ms of it. Before the pool reset (master 28d5c36) `instantiate` was 11-18 µs and `finish` 8-11 µs.

One bench is not criterion, and runs as its own job of the same workflow:

    cargo bench -p calimero-node --bench cluster_throughput -- --secs 20 --out cluster-throughput.json

- `crates/node/benches/request_latency.rs`: one client, one request at a time, for each kind of request (`me`, a stale and a strong view, a call) on the app's leader and on a follower, then writes per second at `--clients` writers (default 1, 4, 16). A fixed per-request cost shows on its own, as the rc.38 heartbeat window did. `--urls` measures a real cluster. Results: [core performance](design/core-performance.md).
- `crates/node/benches/state_on_disk.rs`: one app on a cluster of `--nodes` (3 by default), `--keys` keys written with 64 calls in flight, then overwritten `--rewrites` times. A value is a record of `--app` (`crm`, `chat`, `wiki`, `issues`, `booking`, `iot`, `docs`, `agent`, or `mixed`, the default: each in turn) as JSON text. After each phase, and again after `--settle-secs`, it prints the app's billed state (`calimero_app_state_bytes`) against each node's bytes on disk by directory (store, snapshots, backups), the process's CPU per write, and the cluster's idle CPU (`--out FILE.json`). It sizes what a stored byte and a write cost to serve. Not run in CI: two identical runs differ by about 6% (snapshot and purge timing), too much for a gate.
- `crates/node/benches/state_compression.rs`: what RocksDB makes of each app kind's state. `--mb` of records per kind (`--app` picks one) go through the log store with its real tuning, under hidden keys as an app's own rows are; it prints the `state` column's SST bytes per level as flushes and compactions left them, and again after a full compaction, against the key and value bytes written. The records are `crates/node/benches/realistic.rs`'s: CBOR maps with an app's field names, ids, timestamps, enums, numbers and English (a word model trained on `english.txt`, Pride and Prejudice from Project Gutenberg), 8 kinds at the value sizes the pricing model assumes, the same bytes every run.
- `crates/node/benches/scale_load.rs`: many organizations and people at once (`--orgs`, `--users`, `--think-ms`): a sign-up rush, then each person writing, reading and refreshing on their organization's app, then every owner writing its organization's metadata at once (`--org-write-secs`). It reports rates, p50/p99 and errors, the system log's rate, the process's memory, and the root system state measured and projected to `--project-users`: as one document (its size and encode / decode times, what the system group wrote at every checkpoint before it kept rows) and as rows (their size, the time to write them, to open a machine on them as a restart does and its memory, to read an account, to write a snapshot file), plus node 1's own snapshot build of root's rows and every system group's collections by size. Each node's share of the system family (the tenant and session groups it holds, the entries it applies per second on root, its tenant groups and its session groups) and the process's CPU per phase; `--refresh-rotate-after-secs 0` makes every refresh exchange its token in a session group's log (by default a token is kept for production's hour, so a short run writes nothing), which sizes what session refreshes cost every node. `--urls` drives a real cluster's nodes instead of one in process (`--tee-profile`, `--rp-id`, `--origin`, `--sign-up-invite`, `--sign-up-retries`). Not run in CI.
- `crates/node/benches/cluster_throughput.rs`: calls per second and p50/p99 through a 3-node cluster in one process (the real node, sealed channels, the kv component, merod's Raft timing): 1 app with 1, 16 and 64 calls in flight, 2 apps with 64 each (led by one node and by two), and 64 sessions refreshing back to back. Each row of calls also has the WAL syncs, the appends to followers and the CPU time one call cost the three nodes together. `--sys-read-lease-ms` sets `Config::sys_read_lease` (zero by default), so a run can measure the system read-index round the access-check lease saves on the refresh rows. It builds `apps/fixture-kv` on first use and writes JSON, uploaded as `cluster-throughput-<sha>`; the `compare` job adds a table of it against the base commit's to the PR comment. The [testing page](src/content/docs/contribute/testing.mdx#benchmarks-and-cost-gates) has a reference run.

`master` saves a baseline nightly, and a PR compares against its base commit's (or else its base branch's newest) with `critcmp` (`.github/workflows/benchmarks.yml`): a PR benches only while it carries the `run-benchmarks` label, and then benches every crate, again on each push.
Neither ever fails the PR. On a fork PR the comparison runs but cannot comment (its token is read-only), so read the `compare` job's log.

## Tier 3 - macro

`.github/workflows/e2e.yml` runs the process suite's kv-store soak (`kv-soak` in `crates/node/tests/fault/suite.py`, kv-store's fuzzy load on three `merod run --dev` processes): 30 s on a PR, 900 s nightly, against this tree's `merod` (a release build, job `process-suite`) and against the `merod` in the latest release's image (job `release-process-suite`); `release.yml` runs it for 30 s on a PR's own image. The fuzzy scenarios (`workflows/fuzzy-tests/`) also run 900 s nightly in the in-process scenario shards.
The soak records per-call latency (p50/p95/p99) and calls/s per operation (`soak.py`'s report), shown in the job summary and uploaded with the job's artifact (`process-suite`, `release-process-suite`, `image-e2e-results`); like Tier 2, it gates nothing, and only the pass rate can fail.
The calls run one at a time, so the numbers are one caller's latency and rate, not the cluster's capacity (the cluster bench measures that); compare a night with earlier nights of the same job, and read the release image's rows for the shipped build's speed.
The same nightly run profiles one node through the kv-store soak with `perf record -g` and renders a flamegraph with inferno (artifact `merod-flamegraph`, with the folded stacks for `inferno-diff-folded`).
The [testing page](src/content/docs/contribute/testing.mdx#soak-latency-and-throughput) has the commands and a sample.

## Storage cost gate

`scripts/check-storage-cost.py` runs `state_compression` at 40 MB per app kind and fails when the SST bytes per billed byte of any kind, after a full compaction, rise more than 5% over `crates/node/benches/storage-cost-baseline.json`.
The numbers do not depend on timing: the records and the compaction are the same every run, so a rise is a change to the compression tuning (`crates/log/src/tuning.rs`), the row layout or what an app stores.
CI runs it as the `Storage cost` job of `ci-checks.yml`.
When the rise is intended, record the new numbers and commit the baseline with the change:

    scripts/check-storage-cost.py --update

The gate measures one replica's compacted tables. What a whole cluster keeps per live byte (copies, small apps, files, backups, uploads and memory) is the nightly `crates/node/tests/fault/footprint.py`, whose limits are its `LIMITS`.

## Adding a bench

1. `benches/<question>.rs` in the crate that owns the code, one file per question, named for the question.
2. `harness = false` on the `[[bench]]`, and `bench = false` on the crate's `[lib]` and `[[bin]]` targets.
3. Module docs say what question the bench answers.
4. Never copy a private function's body; add a `pub(crate)` seam instead.
5. Run `cargo bench --workspace --benches --no-run` before pushing.
6. For a crate's *first* `[[bench]]`, add the crate to the `all` list in the `plan` job of `.github/workflows/benchmarks.yml`, or it silently gets no baseline on `master` or the release branch.
   A bench that is not criterion (no baseline for `critcmp`) gets its own job there instead, uploading its report as an artifact named with the commit, as `cluster` does.

## Reading the comparison

The `run-benchmarks` label posts a `critcmp` table against the PR's base commit, but only when benchmarks.yml ran successfully there and its artifacts are still inside the 30-day retention window.
Otherwise the `compare` job posts a "no comparison" message naming which case it hit; read its log before assuming the benchmarks are unchanged.

- Under ~5%: noise. Shared runners vary by more than that between identical runs.
- 5-20% on one benchmark, nothing else: usually noise too. Re-run before believing it.
- A whole group moving one way, or a change in the SHAPE of a sweep: real, and worth explaining in the PR.

