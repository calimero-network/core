# Per-app parallel calls

Status: proposal. Issue: https://github.com/calimero-network/core/issues/5629.

## The problem

Each app instance has one Raft log. Calls to different apps already run fully in parallel: each
has its own group, leader and proposal lock. Within one app, group commit
(https://github.com/calimero-network/core/pull/5586) lets a call build while earlier calls
replicate, so commits overlap. The builds themselves still go one at a time:
`calimero_log::Group::propose_pipelined` holds the group's proposal lock from the build to the
hand-off to Raft, and the WASM run is most of a build.

So one busy app's write rate is bounded by one core's run time per call: about 140 µs on the kv
test app (`calimero_wasm_run_phase_seconds`), roughly 7,000 calls a second at best on one core,
and in practice ~1,450 writes/s at 64 writers on 3 nodes. Two calls that touch different keys
still wait for each other's run.

Every entry also carries the digest of the whole state it was built on (`CallEntry::base_digest`),
and apply refuses it (`conflict`, `Node::call` runs it again) on any other digest. That is what
makes building ahead safe, and it is also what makes two independent calls conflict: once one
commits, the other's whole-state digest no longer matches.

## The idea

Run an app's calls concurrently, each on its own snapshot of the state, and make an entry's
validity depend only on what it read, not on the whole state. This is optimistic concurrency
control, as databases do it:

1. Each run records its **read set**: the keys it read (`StateView::get`) and the ranges it
   scanned (`StateView::range`). Its writes are already recorded: they are the diff the entry
   carries, which followers apply without running the guest.
2. Its entry carries the read set and the **base**: the log index of the state it read.
3. At apply, every replica checks that nothing the entry read changed between its base and now.
   If something did, the entry applies as `conflict` (no writes) and the leader runs the call
   again, as today. Otherwise its writes apply.

Two calls that write different keys and read nothing the other writes both commit. Two calls that
increment one counter conflict, and one runs again: no increment is lost.

## Deciding "changed since base" deterministically

Apply must reach the same decision on every replica, from the log and the state alone (the
node's rule 1, "Determinism"). Three ways, cheapest last:

- **A version per key.** Every write also writes the key's last-written log index (a hidden row
  beside it). A read key is unchanged if its version is at or below the entry's base. Exact, but
  every write writes twice, and a deleted key needs a tombstone version.
- **Recent write sets in the state.** The machine keeps, in its own rows, the keys each of the
  last `W` entries wrote (a ring, trimmed as it grows). An entry is checked against the write
  sets of the entries after its base; a base older than the ring answers `conflict`. Bounded
  cost, and nothing extra per key.
- **Read set as a digest.** The entry carries a digest of the values it read, and apply hashes
  the same keys' current values and compares. One read per key at apply, no extra rows; but a
  range scan's digest must cover the whole range as it is now, so a key inserted into the range
  is caught.

The proposal is the **ring of recent write sets**, with `W` = the pipeline depth cap
(`calimero_log::MAX_PIPELINE_DEPTH`, 32) times a margin, say 256 entries: a call never builds on a
state older than the entries in flight, so its base is always within the ring, and the ring costs
one small row per entry. The digest variant is the fallback if the ring's rows prove costly.

**Ranges.** A scan's read set is its range (start, end, limit). It conflicts with any write in the
range since base, insertions included. The ring holds written keys, so the check is "does any
written key fall in a scanned range". A run that scans a large share of the state conflicts often:
that is correct, and no worse than today.

## Running builds concurrently

- The proposal lock covers only the hand-off, not the run: a call takes a snapshot (the applied
  state plus the entries in flight, as `propose_pipelined` builds on now), drops the lock, runs,
  and takes the lock again only to propose.
- At most `PARALLEL_RUNS` builds of one app run at once (a named limit, rule 7), on the existing
  run pool (`node::off_workers`), so one app cannot take every worker.
- **Ids and timestamps.** A run takes its unique-id range (`term.seq.n`) and its timestamp
  (`Node::stamp`) before it starts, under the lock, so concurrent runs never share an id.
- **Effects outside the app stay serial.** A run that makes a synchronous xcall or an outbound
  request is stopped at that point and built again on the applied state, alone, as a build ahead
  of the log is now (`Basis::ahead`, https://github.com/calimero-network/core/pull/5612). Those
  effects cannot be undone by a `conflict`, so they must never rest on a state that may be
  refused.
- **Entries from elsewhere** (timers, actions, uploads, membership changes) keep building on the
  applied state; their writes go into the ring like any other entry's, so a concurrent call that
  read what they wrote conflicts.

## Log shape and rollout

- `CallEntry` gains `reads` (the read set: keys and ranges, bounded by a named limit, and
  hashed or truncated past it, falling back to the whole-state digest) and keeps `base_index`.
  An entry with `reads` is judged by the ring; one without it, by `base_digest` as now.
- That changes what apply does with an entry, so it is a `Feature` (`ParallelCalls`, the release
  it ships in) and raises `ENTRY_FORMAT`. A release that does not read the format stops the group
  on such an entry rather than applying it otherwise; no leader writes it below the cluster
  version that brings it (the compatibility rule, "Changing a stored format").
- The ring's rows are part of the app's state, so they go into snapshots and the state digest
  like any other row. No store format change: they are rows of an existing shape.

## What it costs

- Per call: recording the read set (a vector push per `get`, per `range`), one ring row per entry,
  and at apply one lookup per read key against the ring's recent write sets.
- Entries grow by the read set. A call that reads few keys (the common case) adds tens of bytes;
  a heavy reader falls back to the digest.
- Conflicts become per key: a hot key still serializes the calls that write it, as it must.

## How it is measured

- `request_latency` with 64 writers on one app, each on its own key: writes/s and p50/p99 before
  and after. The expectation is near-linear growth with cores until the Raft commit becomes the
  limit.
- The same with every writer on one key: no worse than today (each conflicts and runs again; the
  conflict rate is reported).
- The phase metric shows run time unchanged per call; the gain is overlap.

## Steps

1. Record read sets in the host core (`StateView` reads), no behaviour change; measure the
   overhead.
2. The ring of recent write sets in `AppMachine`, written at apply; no behaviour change.
3. `ParallelCalls`: entries carry `reads`; apply judges by the ring; builds still serial.
   Regression tests: concurrent increments lose none; disjoint keys never conflict.
4. Concurrent builds (`PARALLEL_RUNS`), ids and timestamps taken before the run; effects outside
   the app serial. Benchmark.

Each step is one PR with its own test and numbers.

## Open questions

- Should reads of the app's own metadata (bundle, head, quotas) count as reads? They change
  only on upgrades and settings, which are entries from elsewhere; counting them makes an
  upgrade conflict every call built across it, which is the current behaviour and probably right.
- Search indexes and blobs read by a run: a search query reads a derived index, not rows. Treat
  a search as a read of the whole app (always conflict on a write since base) until a finer rule
  is worth it.
