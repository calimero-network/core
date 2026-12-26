# Core performance: the merged list

Two products built on core measured it on 1.0.0-rc.38: Confidential SQL and Confidential Docs (their
briefs: "Core optimizations from Confidential SQL" and "Core optimizations found while building
Confidential Docs", 29 November 2026). The system-group sharding work
([calimero-network/core#5583](https://github.com/calimero-network/core/pull/5583)) measured the cluster's control plane and its behaviour at many organizations and people. This
note merges the three into one list. Each item is re-measured on current code before it is built,
and the measurement is recorded here.

## How to measure

- `cargo bench -p calimero-node --bench request_latency -- [--nodes 3] [--clients 1,4,16,64]`:
  one client, one request at a time, for each kind of request (`me`, a stale and a strong view, a
  call) on the app's leader and a follower; then writes per second at 1, 4, 16 and 64 writers. With
  `--urls` it measures a real cluster (`merod local`, or separate machines).
- `cargo bench -p calimero-node --bench cluster_throughput`: calls per second for one and two apps,
  and session refreshes, with the system log's entries per second.
- `cargo bench -p calimero-node --bench scale_load`: many organizations and people, a sign-up rush,
  then think-time load; `--urls` for a real cluster.

Every figure below is from one 4-core machine with every node in one process (or `merod local`),
mock attestation and no network. A real cluster adds network latency to each round and TDX to each
node.

## The list, in order

| # | Item | Source | Status |
|---|---|---|---|
| 1 | The ~7 ms every request paid on 3 nodes | Docs 1, SQL 3 | **Fixed on master** (#5511); measured below |
| 2 | Pipeline writes per app group | Docs 2, SQL 2 | Profiled below; design open |
| 3 | The per-call cost on one node | Docs 3, SQL 5 | Profiled below (together with 2) |
| 4 | Pre-initialized component instances | SQL 1 | **Measured** on Docs (below): build-time pre-initialization has nothing to remove; instances made ahead would save ~12 µs of latency a request |
| 5 | Share leadership rounds for strong app views | SQL 3 | Not started; `ReadRounds::round` is generic now |
| 6 | A host function for HMAC-SHA256 | Docs 4 | **Measured, not built** (below): no faster than guest code |
| 7 | A binary log entry format (`ENTRY_FORMAT` 2), then a larger argument cap | SQL 4, SQL 6 | Not started |
| 8 | Clients send to the leader the `421` names | SQL 6 | Not started |
| 9 | The test harness copies an app's state per call | Docs 5 | Not started |
| 10 | Fix the read lease's exchanged-refresh errors before any lease is turned on | scale test | **Fixed** with the sharding ([calimero-network/core#5583](https://github.com/calimero-network/core/pull/5583), `refresh::a_lease_never_hides_the_token_the_last_refresh_issued`) |
| 11 | Admission control: refuse early (`503`) rather than collapse past saturation | scale test | **Built**: `--max-inflight-requests` (512), jittered client retries |
| 12 | The sealed handshake cap (100/s per node) and the client's retry of `busy` | scale test | **Built**: `--sealed-handshakes-per-second`, five retries |
| 13 | The sign-up rate default (30 per node per minute) | scale test | Decision |
| 14 | Size-aware snapshots (`snapshot_scale_bytes`) are off by default | this note | **Decided and built** (below): on by default at 16 MiB; `--snapshot-scale-bytes 0` turns it off |
| 15 | The system state is one JSON document (~100 MB per 100,000 people) | scale test | Not started |

Decisions rather than tasks (Docs): a JSON type in the app interface; parallel logs within one
dataset (only on measured need).

## 1. The ~7 ms on 3 nodes: fixed on master

On rc.38 an empty view took 7.5 ms (stale) and 14.2 ms (strong) on 3 nodes against 0.7 ms on one,
and a single write 8.3 ms. The cause: every Raft heartbeat, including the empty append openraft
sends to confirm leadership for a fresh read, waited `HEARTBEAT_BATCH_WINDOW` (5 ms) to be batched
with others before it went out. A stale view still paid one such round (the access check's system
read index, `Node::sys_fresh`, with the lease at 0); a strong view paid two (that and the app's own).

#5511 (`perf(log): take the read-index confirm off the idle-heartbeat batch window`, merged the
day rc.38 was tagged, after it) sends a heartbeat at once unless it falls within
`TICK_COALESCE_GRACE` (10 ms) of the ticker's firing, so idle heartbeats still batch and a read's
confirm does not wait. Past about 1,500 groups a node's heartbeats took longer than that grace
to reach the batcher and went alone (5,000 idle groups: 3,577 messages a tick to one peer); the
batcher now holds a group's first empty append of each tick for its batch and sends any later
one (a confirm) at once, so 5,000 groups send 15 (`HeartbeatPacing`, `crates/log/AGENTS.md`).

Proof, `request_latency`, 1 client, p50, in process:

| Request | 1 node | 3 nodes, rc.38's window restored | 3 nodes, master | 3 nodes, master, `merod local` |
|---|---|---|---|---|
| `me` | 0.28 ms | 7.04 ms | 0.56 ms | 0.61 ms |
| view, stale | 0.52 ms | 7.48 ms | 0.83 ms | 0.90 ms |
| view, strong | 0.56 ms | 14.13 ms | 1.07 ms | 1.09 ms |
| call | 1.24 ms | 8.31 ms | 2.25 ms | 2.23 ms |

Restoring the old window on master (every heartbeat waits 5 ms) reproduces the products' rc.38
figures to within 0.1 ms. With a 1 s system read lease the 3-node `me` falls from 0.56 to 0.25 ms:
the access check's round is ~0.3 ms now, not 7.

What remains for the products: move off rc.38. Their write ceiling should rise from ~146/s to
~500/s on 3 nodes (below).

## 2 and 3. Writes per app group: where each write's time goes

Writes per second on master, one app, `request_latency --clients 1,4,16,64`:

| Writers | 1 node | 3 nodes |
|---|---|---|
| 1 | 746 | 333 |
| 4 | 860 | 422 |
| 16 | 802 | 511 |
| 64 | 769 | 435 |

The 3-node ceiling is ~500/s, up from rc.38's 146/s by item 1's fix alone, but it is still flat as
writers are added: proposals on one group run one at a time (`Group::propose_led_staged` holds the
proposal lock from the read step through the commit). Timed under that lock (temporary counters,
removed after measuring), per write:

| Stage, under the proposal lock | 1 node | 3 nodes |
|---|---|---|
| Build: read the state, run the guest | 0.23 ms | 0.24 ms |
| Leader's synced log append (`put_entries`, off the workers) | 0.37 ms | 0.41 ms |
| Replication round: send, follower's synced append, answer | — | ~0.97 ms |
| Save the commit index (unsynced) | 0.07 ms | 0.09 ms |
| Apply on the leader (`apply_batch`, digest, commit) | 0.20 ms | 0.23 ms |
| Total held | ~1.0 ms | ~1.95 ms |

A synced RocksDB write alone takes ~0.15 ms on this disk; the log append's extra ~0.2 ms is the hop
to the blocking pool and RocksDB's write path. No single stage dominates: the time is a chain of
serial steps, half of it the replication round on 3 nodes. So shaving one stage buys little; what
buys a multiple is overlapping writes, which also lets RocksDB share one sync between them and one
replication round carry several entries.

### Pipelining: what it takes

openraft 0.9 can submit an entry without waiting for its commit (`Raft::client_write_ff` returns
the receiver), and it appends entries in the order they are submitted. The proposal lock could
then be released once entry n is submitted, and entry n+1 built at once. The rules stay:

- Entry n+1 names entry n's log index as its `base_index`. That index is predicted (the last
  submitted index plus one); a wrong prediction, or entry n committing as `conflict`, makes n+1
  commit as `conflict` too, and `Node::call` runs it again, as it already does for a deposed leader.
  Apply's check is unchanged, so no entry-format change and no Feature gate.
- The hard part is the speculative state: entry n+1 must be built on the state after entry n.
  The build reads more than rows: the guest's state view (`AppMachine::view`, rows in RocksDB) and
  blob view, the compute runs (`runs_provider`), the unique-id sequence (`next_id` from the
  component head), the entry's timestamp (`stamp`) and the idempotency records (a retried call
  whose first try is still in flight must not run twice). Each needs an overlay of the in-flight
  entries' effects, in all three logged call paths (`node/component.rs`).
- A reply is sent only once its own entry commits; idempotency records are written at apply, so
  they follow commit order.
- Validation: the seeded fault simulator (`calimero-log`'s `tests/sim.rs`) with pipelining on, the
  linearizability suite (`rooms_fault.py`), and `request_latency` at 16 and 64 writers.

Expected: the ceiling then set by the build (~0.25–0.35 ms of guest per write, ~3,000/s per app on
this machine) and by the machine's CPU rather than by the round trip.

## Items not yet measured on master

Items 4 to 15 keep their briefs' evidence (rc.38). Each gets a `request_latency`, `cluster_throughput`
or `scale_load` run on master before it is built, recorded under its own heading here.

## 3 and 4. The per-call cost on a real component (Confidential Docs)

`cargo bench -p calimero-app-engine-wasmtime --bench run_phases -- --docs <mdma>/products/confidential-docs/docs`
([benchmarking](../benchmarking.md) has the table) runs `bench.py`'s workloads through the engine on
1,000 preloaded documents and reads `calimero_wasm_run_phase_seconds`' own observer. On master
(28d5c36):

- `store` + `instantiate` + `finish` is 24-30% of a Docs write or point read (25-30 µs of
  80-110 µs), 52% of `whoami` (the smallest request), and 7-16% of a range, a count, an aggregate
  or a 100-document read. On kv it is about half. The per-instance cost matters for small
  requests; a Docs request is mostly its own work.
- `instantiate` is 11-13 µs on Docs and runs 25 instructions of guest code (kv: 18 µs, 52
  instructions). Neither component has a start function: a Rust wasip2 guest runs its
  constructors at its first export call. So **a build-time snapshot of the start code
  (calimero-network/core#5631, option B) would remove nothing** and is not built. What
  `instantiate` costs is the pool slot, the memory image and linking: the pool reset of
  calimero-network/core#5644 and fresh instances made ahead (option A, latency only) are what
  remain.
- Measured again after the pool reset (calimero-network/core#5644, master 0b1a5ab): `instantiate`
  9.6-10.5 µs on Docs (kv 16), `finish` about halved, and the small calls' own `call` shorter too
  (a slot reset no longer happens there). A Docs write or point read is 53-80 µs, of which
  `store` + `instantiate` + `finish` is 23-32%; `whoami` is 21.8 µs, 73% of it per-instance;
  kv `get` 76%. Fresh instances made ahead (option A) would take `store` + `instantiate`
  (~12 µs on Docs) off each request's latency, about a fifth of a write and half of the smallest
  requests; the CPU spent is the same.
- `find100_hashed` (a policy that hashes `_id`) takes 4.2 ms against 0.45 ms for the same read
  in the clear. Not the hashing: a hidden `_id` orders the answer by its hash, so the page has no
  read cap and reads, decodes and masks all 1,000 matches to keep 100 (Confidential Docs'
  `engine/mod.rs`, the `hidden_id` branch of `find`). That is the app's to change (a hash-ordered
  index, or a cap once the order is known), not core's: calimero-network/mdma#1086.

## 6. A host function for HMAC-SHA256: measured, not built

A prototype `calimero:app/crypto@0.5.8` (`hmac-sha256` on `ring`, charged like every host
call) against the same HMACs in guest code (`hmac` 0.12 and `sha2` 0.10 compiled to the guest, as
Confidential Docs does), 1,000 MACs of a 32-byte key and a 44-byte message in one view, master
28d5c36 on the 4-core VM:

| 1,000 MACs | Time | Fuel |
|---|---|---|
| guest code | 0.85 ms | 13.2 M |
| host, one call a MAC | 1.43-1.51 ms | 4.3 M |
| host, one call for all 1,000 (`list<list<u8>>` in, 32 bytes a MAC out) | 0.80 ms | 4.7 M |
| for scale: 1,000 calls of `context.app-id` | 0.31 ms | |

A MAC in guest code is about 0.85 µs; natively, on this machine, 0.24-0.34 µs (`ring` and
RustCrypto alike). A host call costs 0.3 µs before any work, and more with list arguments and a
list answer (the answer is written through the guest's allocator), so a MAC a call is 70%
slower than guest code and a batch of 1,000 is 6% faster, within this machine's spread. Docs'
hashed reads are bound by the documents they read (item 3, above), not the hashing. So the host
function is not built (calimero-network/core#5634, closed): it does not make the read it was for
faster, and per call it is slower. It would be reconsidered for a hash whose guest cost is far above a host call's
(a large message, a password hash) or after host calls themselves get cheaper.

## 14. Size-aware snapshots: on by default

A group built a full snapshot every 1,000 applied entries whatever its state's size, and a full
snapshot re-seals the whole state. Measured on master (December 2026) with Confidential SQL's bench, 16
clients, on a 3-node `merod local` on the 4-core machine: after bulk inserts grew the state to ~1 GB
across the 3 nodes, each node rebuilt a ~2.7 s full snapshot every few seconds, about 1-1.3 of the 4
cores spent on it without pause. With the cadence effectively off on the same grown data:

| Statement | Fixed 1,000-entry cadence | Cadence off |
|---|---|---|
| INSERT | 246/s, p99 200 ms | 402/s, p99 68 ms |
| UPDATE | 267/s, p99 268 ms | 386/s, p99 80 ms |

Decided: `Config::snapshot_scale_bytes` defaults to 16 MiB (`DEFAULT_SNAPSHOT_SCALE_BYTES`, merod's
`--snapshot-scale-bytes`; `0` restores the fixed cadence), and `merod local` takes
`--snapshot-every` and `--snapshot-scale-bytes` as `merod run` does. A group then snapshots every
`1000 * clamp(state_bytes / 16 MiB, 1, 64)` applied entries, and only once the log since the last
snapshot takes over twice its budget (`cut::is_long_after`). Why 16 MiB:

- A state under 16 MiB keeps the 1,000-entry cadence, as before: at the rate measured above (a
  third of ~1 GB re-sealed in ~2.7 s, ~120 MB/s) such a build takes a tenth of a second or so,
  so small apps, and every test that sets no scale, behave as they did.
- Above it, the whole-state re-seal is bounded to about 16 KiB per applied entry (the scale over
  the 1,000-entry base) whatever the state's size, up to 1 GiB, where the cap of 64 intervals
  holds: the log between two snapshots never exceeds 64,000 entries, so a catch-up's replay and
  the log on disk stay bounded.
- At the measured state (~330 MB a node, ~20 units) a node builds once every ~20,000 entries
  instead of every 1,000: at ~400 writes a second, one ~2.7 s build every ~50 s rather than every
  ~2.5 s, about 5% of a core instead of the whole one measured, which is near the "cadence off"
  numbers above.
- `calimero-log`'s `snapshot_amplification` test shows the mechanism at test scale (20 re-seals
  of a ~1 MiB state over 400 entries at the fixed cadence, 1 with a 128 KiB scale).

Building it found that the engine-driven cadence triggered builds on the leader only, so under a
size-aware cadence a follower never snapshotted and never purged its log. Every replica now
cuts its own by size (`every_replica_cuts_its_log_when_the_cadence_is_size_aware`). Snapshots are each replica's own and their format does not change, so nodes
on different settings (a rolling upgrade from the fixed cadence) share a log safely: no Feature
gate, no format raise.
