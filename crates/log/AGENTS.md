# calimero-log

Replicated log for the node: one Raft group per
app instance plus a system group per cluster, on [openraft](https://docs.rs/openraft) 0.10 (storage, state machine and network v2; `Raft<M>` is
`openraft::Raft<TypeConfig, StateMachine<M>>`).

- `Engine` hosts every group of one node; `Group<M>` is one group with state machine `M: Machine`.
- `Group::propose` serializes proposals per group and builds on the applied state
  without a majority round first (its metrics say it leads, or openraft's core
  refuses a follower at once). The machine must refuse at apply a command built
  on other state (the node's `AppMachine` records its own last entry as
  `base_index`, checks it at apply and answers `conflict`; the builder's
  `u64` is the log's applied index, which counts blank and membership entries), so a deposed leader's stale build commits as a no-op or not at all. A `Reply` is a read: it is confirmed with
  `ensure_linearizable` and built again if entries committed meanwhile, so the
  builder may run twice (`FnMut`). Regression:
  `a_stale_build_by_a_deposed_leader_never_applies`.
- A membership change of the node's replica moves waits with `Group::wait_following` (until a
  follower has an entry, for as long as it gets further, by its log or by the snapshot pieces it
  answered, `network::SnapshotsSent`), keeps this node's proposals out with
  `Group::hold_proposals` (the proposal lock, the pipeline drained and the whole log applied)
  until the change ends (`Group::change_voters_held`, which names the hold's leader term)
  and, where the leader leaves, waits for `Group::wait_stepped_down`: a removed leader goes on
  committing for a moment. Regressions: `a_learner_is_waited_for_while_it_gets_further`,
  `held_proposals_wait_and_the_ones_before_are_applied`,
  `proposals_stay_held_until_a_voter_change_given_up_on_ends`. A change whose leader is deposed
  is answered at once, as one that may still commit
  (`a_voter_change_is_answered_once_its_leader_is_voted_down`).
- Read leases (`Group::set_read_lease`, off by default): after a majority round that confirmed it
  leads, a leader serves `read_strong` at its commit index without a round until the round's start
  plus `lease_len` (the shortest election timeout less a tenth, at least 50 ms), while it still
  leads the same term with the same membership. It rests on openraft's followers refusing to vote
  within their leader lease, a restarted one too (openraft 0.10 reloads the stored vote with the
  time it loaded it): `a_core_that_just_restarted_does_not_grant_a_vote_while_its_leader_lease_may_run`
  guards that. A leader ends its lease before it hands its lead on, takes none in that term again,
  and takes none once voted out (`LeaseSlot`). Regressions: `tests/lease.rs`.
- Every leadership confirmation (`confirm_leader`: `read_strong`, a `Reply`, a build's term)
  retries a round that missed a majority once per heartbeat, up to `election_max_ms`: one
  slow heartbeat round (each waits one `heartbeat_ms`) is not a lost leader. Regressions:
  `a_strong_read_outlasts_a_heartbeat_round_its_followers_answer_late`,
  `a_leader_check_asks_again_after_one_heartbeat`.
- `Group::propose_led` is `propose` that also hands the builder the `Leadership`
  (the term the same leadership check found: the metrics' term when they say this
  node leads, else the Raft core's after a confirmation; no extra round). Once per
  term this node leads in, before its first proposal there, it waits (up to
  `CATCH_UP`, then `Unavailable`) until it has applied its whole log: a leader
  restored into its old term (a restart, no election) can hold entries it
  appended past the commit index it saved, which is not synced. The node's
  component apps take their unique ids (`term.seq.n`) from it.
- `Group::propose_led_staged` is `propose_led` in two steps, for a build that is slow
  (the node's logged runs: a guest that may wait in its host calls). The builder gets
  `Stage::Read(&M, applied)` under the applied state's read lock and answers
  `Staged::Done(Proposal)` or `Staged::Run(P)`; the lock is released and it gets
  `Stage::Run(P)` and answers the proposal. `P` is owned (it carries no borrow of the
  machine), so the compiler keeps the slow part off the lock. **The contract:** the
  proposal lock is held from the read step through the commit, so proposals on a group
  still run one at a time and a read step sees every earlier proposal of this node applied;
  an entry from elsewhere (a barrier through `Group::write`, a membership change, an earlier
  leader's) may now apply while the run step runs, and since it is before the run's entry in
  the log either way, the machine's base check refuses the run's entry (`conflict`) and the
  caller builds again, as before; what changes is that it no longer waits, nor do the
  group's readers (std's `RwLock` queued every read behind a waiting apply). `propose` and
  `propose_led` are the one-step form (`at_once`). Regression:
  `a_staged_build_runs_off_the_read_lock_and_the_next_proposal_sees_it_applied`.
- `Group::propose_pipelined` is `propose_led_staged` without waiting for the commit before the
  next proposal builds: the proposal lock is released once the entry is handed to Raft
  (admitted only in the term it was built in, as every `propose_led*` entry is), and the next
  proposal builds on a copy of the machine (`Machine::fork`, default `None`: no pipelining) with
  the entries in flight applied ahead of the log, over the group's rows with their writes as an overlay (`GroupState::with_overlay`).
  The overlay is one persistent map (`Ahead`, an `imbl::OrdMap`): each entry built ahead adds
  its rows and each entry the group applied takes out the keys no later entry in flight wrote
  again, so a build reads it with no copy of the rows in flight. Regressions (`lib.rs`,
  `ahead_rows`):
  `a_key_a_later_entry_in_flight_rewrote_outlives_the_earlier_ones_apply`,
  `a_view_taken_earlier_is_unchanged_by_later_adds_and_applies`. The builder gets `Basis::digest`,
  the digest of the state it reads (`StateTx::digest`: the batch's base digest plus its
  writes so far), and must put it in the entry; the machine refuses the entry at apply on any
  other digest. An entry that took another index than predicted, failed, or answered
  otherwise than ahead of the log marks the chain broken, so the next proposal waits for the
  entries in flight and builds on the applied state; a `Reply` built ahead waits likewise and
  builds again. `propose`, `propose_led` and `propose_led_staged` wait for the entries in
  flight first. `Basis::ahead` tells a build that it reads entries in flight (a state that
  may never exist): one with an effect outside the group answers a `Reply` instead, and is
  built again on the applied state (the node's runs: another app's call, an outbound
  request). At most `MAX_PIPELINE_DEPTH` (32) entries are in flight; the next proposal
  waits for one to answer. Regressions (`tests/pipeline.rs`): `pipelined_increments_lose_none`,
  `an_entry_from_elsewhere_between_pipelined_ones_loses_no_increment`,
  `an_effect_outside_the_group_is_never_made_from_a_build_ahead_of_the_log`.
- `Proposal::ReplyAfter` is a `Reply` that leaves entries: confirmed as a reply is, then its
  entries are appended with the proposal lock still held, so its caller does not wait behind the
  proposals queued after it (the node's calls that timed out: what they used). The answer
  stands whether or not the entries commit; `Proposed::left` says which did.
- A stopped Raft core restarts (`supervise`, one task per group, ended with it):
  openraft stops a group's core for good on a storage error, a failed apply or a
  panic, so as it stops `StateMachine::apply` drops what it applied in memory and
  reads the state and applied index back from the disk (`machine::reload`; the
  machine's `restore` rereads everything, an in-memory one from its checkpoint, or
  from nothing when `data` is empty), and a panic in `Machine::apply` is caught and
  fails the batch like a refused write. After `RESTART_FIRST` (1 s, doubled per stop
  within `RESTART_MAX`, 5 min, ±25 % jitter) `Group::restart` syncs the write-ahead log
  (the new core counts every entry it finds as this node's; test:
  `a_restarted_core_answers_for_no_entry_that_is_not_synced`) and, unless the group was closed
  meanwhile (test: `a_group_removed_while_its_core_restarts_leaves_the_log_to_the_next`), starts a new core on
  the same `Shared`, `GroupState` and applied watch, so readers and subscribers keep
  their handles; `Group::raft()` answers the current core. `Group::stopped`,
  `Status::stopped`/`restarts` (not serialized). The engine's `shutdown` and
  `remove_group` close a group first, so it is never restarted after. Regressions
  (`tests/cluster.rs`): `a_batch_that_fails_to_commit_stops_the_group_which_reloads_and_restarts`,
  `a_machine_that_panics_stops_the_group_which_reloads_and_restarts`,
  `a_fault_that_outlasts_a_restart_backs_off_and_shows_in_the_status`.
- Test hooks (feature `testing`, never in a release build):
  `testing::lose_unsynced_log(dir)` cuts a closed store's write-ahead log back to its last
  sync, as a power loss does (the simulator's crashes);
  `testing::fail_applies(dir, group, n)` makes the next `n` applied batches of a
  group fail to commit, as a disk answering EIO would;
  `testing::fail_syncs(dir)` / `heal_syncs` make the syncs of the log an append or a restart
  asks for fail, not a write synced as it is made, such as a vote;
  `Engine::lose_unsynced_writes(group)` drops a group's commit index and applied
  batches from then on, as a crash before they reach the disk would;
  `testing::hold_apply(dir, group)` / `release_apply` hold every apply of a group
  on the node opened at `dir` (from its next start), so a test decides when a
  restarted leader catches up; `testing::apply_waiting(dir, group)` says an apply
  waits at that hold now (its commit index already saved). Used by the node's
  `unique_ids_survive_a_crash_before_the_commit_index_reaches_the_disk`;
  `testing::slow_close(dir, delay)` makes closing that node's store wait first,
  as a stalled last holder would (`tests/store_close.rs`);
  `testing::cut_off(dir, group)` / `reconnect` make a node refuse a group's messages;
  `testing::hold_build(dir, group, BuildPoint)` / `build_waiting` /
  `release_build` hold a snapshot build before it reads the applied state or
  before it records its file (`machine::build_races`);
  `testing::slow_synced_writes(dir, group, delay)` / `heal_synced_writes` make
  a group's synced writes (appends, votes, purges) block for `delay` longer
  holding the node's write path, as a slow fsync holds RocksDB's write group
  (every other write of that node waits meanwhile, except behind an append's sync, which
  RocksDB runs beside them; a heal lets one waiting now go on), and `synced_write_waiting` names the write waiting there, so a test
  holds one and checks what runs meanwhile (`tests/slow_disk.rs`).
- A file that may grow large is written through `SteadyFile`, which syncs it every 8 MiB, and RocksDB's
  table and blob files are opened to do the same (`tuning.rs`): one that reaches the disk only with a sync
  at its end holds the log's own syncs up for seconds, and a leader that waits so long loses its groups.
  Regression, nightly: `tests/flooded_disk.rs`. Clippy refuses `File::create`, `OpenOptions::open`, `fs::copy`
  and `fs::write` here and in `calimero-node`: a file that stays small says so in an `#[expect]`.
- Disk work never runs on an async worker: every group of a node shares them, so
  a slow fsync or a long apply there would hold up the other groups' heartbeats
  and start elections across the cluster. `RaftLogStorage`'s append, `save_vote`,
  `truncate_after`, `purge` and `save_committed`, and the state machine's `apply` (the
  machine, its commit, the `shared` write lock that waits for a proposal's build),
  snapshot build and install, `applied_state`, `StateMachine::open` in
  `start_group` and a restart's `reload` run on tokio's blocking pool
  (`store::off_workers`); each is still awaited, so a vote is durable before the
  reply and the commit index saved before the entries apply. An append returns once
  its entries are written unsynced (readable, so a leader replicates them while its
  own fsync runs) and calls its `IOFlushed` callback only after `Db::sync`, one fsync of
  the write-ahead log on the blocking pool that every append waiting as it starts shares
  (`flush.rs`: one thread syncs for the node, an append that arrives meanwhile waits for the
  next sync, and a sync that fails or panics fails its own appends alone): openraft counts
  the entries as this node's
  (a follower's answer, the leader's share of a commit) only then. Regression:
  `an_append_is_acknowledged_only_once_synced` (`tests/slow_disk.rs`). An unsynced write waits for the disk too: RocksDB writes in
  groups, and one that arrives while another group's synced write is in its
  fsync joins or queues behind it (`save_committed` left inline stalled CI's
  one worker 357 ms). Log reads and the small snapshot file opens stay inline
  (a read takes no part in the write path). Regression:
  `a_slow_disk_under_one_group_does_not_stall_the_others` (one worker thread; a
  group's synced writes slowed 250 ms stalled it 750 ms before; then the healthy
  group's commit reaches a node while a held synced write has that
  node's write path, and the worker must run while the same write still waits:
  told by order, not latency, since a loaded runner's own fsync can take 300 ms).
- A read of the applied state waits off the async workers too (`machine::read_applied`:
  `Group::read_local`, a proposal's build, `digests`). An apply holds the state's write
  lock while its batch commits, so readers never see a state the disk does not hold,
  and that commit queues behind any other write's fsync; a reader that waited for the
  lock on a worker stopped it for as long as the disk took (the node's `Node::sys` is
  `read_local`, so one handler or background task did). A free lock is taken at once,
  a held one is waited for through `store::wait_off_workers` (`block_in_place` on a
  multi-threaded runtime, inline elsewhere). `testing::writes_queued(dir)` counts the
  writes waiting behind a held synced write. Regression:
  `a_state_read_waiting_for_an_apply_behind_the_disk_leaves_the_worker_free`
  (`tests/slow_disk.rs`, one worker: it ticked 0 times in 300 ms before, as CI's node
  `a_blob_put_waiting_for_the_disk_leaves_the_async_worker_free` once did).
- `Engine::store_watch` reports the store open until RocksDB has closed and
  released its lock (`Db::closed`, the last field), not merely until the last
  `Arc<Db>` starts dropping.
- Storage (`store.rs`): one RocksDB per node (`<data-dir>/store`), opened with
  `tuning`'s column and table options (one bounded block cache,
  `BLOCK_CACHE_BYTES`). Column families `log`, `meta`, `state`, `blobs`. Rows are
  stored as they are, every value CBOR (`calimero-cbor`): the data directory is on the data disk the TD
  encrypts itself (mero-tee's LUKS2 volume with integrity, keyed by mero-kms), which
  merod requires of a node whose storage key comes from mero-kms (`--kms-disk-evidence`,
  else a data directory on tmpfs). Sealed with AES-256-GCM under the storage key, bound
  to column, group and key, are only the node's own rows (`NODE_ROWS`: store format, rollback
  counter; a store opened under another key is refused by them) and a snapshot file's
  rows (`Db::seal_state` as it is built, `open_state` as it is installed), so snapshots
  keep the shape every release reads. A machine can hide a key (`StateTx::put_hidden`):
  the row is keyed by an HMAC and the key travels inside the value. Under a tag in
  `Config::ordered_tags` it lies by its key instead and is read through `GroupState::records`
  (`records.rs`); whatever leaves the `state` column (digest, size, snapshot, backup) goes through
  `Db::portable`, so nodes with and without the setting agree
  (`a_node_with_ordered_rows_joins_replicas_with_hidden_ones`). Log appends, votes and blobs are
  synced; concurrent groups share one WAL sync. The
  commit index (`save_committed`) is not synced: a node that loses it, or keeps
  an older one, learns it again and applies each entry once (disk and
  in-memory machines: `a_lost_or_older_commit_index_is_learned_again`,
  `an_in_memory_machine_applies_each_entry_once_after_losing_its_commit_index`).
- State machines (`machine.rs`): a `Machine` writes through `StateTx` in `apply`;
  each applied batch commits its writes and the applied index in one batch, so a
  restart resumes instead of replaying. A machine that cannot apply an entry (one
  it cannot decode, a row it read but cannot decode) calls `StateTx::fail`, and a
  `StateTx` read that fails (a storage fault, a malformed hidden row) fails the batch
  itself and reads as absent: no later entry of the batch is applied,
  the applied index stays where it was, and the batch's error stops the group's
  Raft core there (stop rather than diverge); restarted, it stops there again, with backoff. Regression:
  `a_failed_batch_stops_that_nodes_group_on_the_entry`,
  `a_row_a_replica_cannot_read_stops_it_rather_than_applying_differently` (the
  `testing::fail_state_reads` hook makes a node's reads of a group fail).
  `GroupState::get` (views, routes) still reads a fault as absent and logs it; a
  machine's `restore` reads with `GroupState::try_get`, and `scan_hidden` fails on a
  malformed row. `Machine::IN_MEMORY` machines keep state in memory and are
  checkpointed with each snapshot instead (only test machines now: the node's system
  machine keeps its state as rows). `Machine::committed` tells a
  machine its last applies' batch committed: one that keeps an entry's writes in memory for
  the later entries of its batch to read (the node's system machine) lets them go there; a
  batch that fails to commit is followed by `restore` instead.
  `Machine::snapshot` answers a `Result`: a state that does not serialize fails the
  build (logged with the group) and keeps the last checkpoint, never an empty one that
  a receiving node fails to restore. Regression:
  `a_state_that_does_not_serialize_builds_no_snapshot_and_keeps_the_checkpoint`.
- A node that joins after a replace (`Group::replace_state`, `replace_state_rows`) gets the
  replaced state by snapshot: the replace writes the `replaced` meta row in the batch that
  switches the state, and adding a learner first settles that row (`Group::hand_on_replaced`:
  a served snapshot of that state, the log purged through it).
  Regression: `a_node_that_joins_after_a_replace_holds_the_replaced_state`.
- `Replay` (`machine/replay.rs`) builds a group's state again from its entries in a store of its
  own: the same rows and digest at the same index. `sealed_file.rs` is a file of sealed frames;
  `squeeze.rs` compresses each before it is sealed, where that is smaller, and pads it.
  `state_copy.rs` is a group's rows in such a file, a backup's full copy.
  The node's build of an app's state at a minute (`crates/node/src/backup/build.rs`) uses both.
- Snapshots: files of sealed frames under `<data-dir>/snapshots`, streamed from a
  RocksDB snapshot (never the whole state in memory). openraft hands the network the
  whole snapshot (`RaftNetworkV2::full_snapshot`, its data `SnapshotData::File`: a lease on the
  file and the id the frames are sealed under); `network::Connection` sends the file in
  `SNAPSHOT_CHUNK_BYTES` pieces (`RpcRequest::Snapshot`, a `SnapshotChunk`), each answered
  before the next, and the receiver writes them in order to `g<group>-recv-*.snap` and
  installs the file whole on the last (`Raft::install_full_snapshot`); a piece out of
  order is refused and the leader starts again (`a_snapshot_of_several_pieces_reaches_a_new_node_whole`).
  An install may outlast the wait for that last answer: the leader then lets go of the file and
  asks, with an empty append that follows the snapshot, until the follower has installed it
  (`Connection::wait_installed`; regressions: `slow_installs` in `tests/cluster.rs`). Every node of a cluster shares K_r, so a follower opens a leader's file.
  Installing writes the next state generation (`group ‖ generation ‖ key`) and
  switches in one batch: a crash mid-install keeps the old state. From the switch until the
  machine has read its state back, seconds for a large one, `Group::installing` is true and
  a read waits: a caller that has another replica asks that one. An install that fails
  there reads the state again from the disk, as a failed apply does (`machine::reload`); if that
  fails too it stays true until a restarting core has read the state. openraft runs
  a build beside installs: a build reads its generation, index and view under
  the `shared` read lock, and records its file under `GroupState`'s
  snapshot-record lock only if the generation is unchanged (an install or
  `replace_state*` switches and records under that lock); otherwise it builds
  again, never failing (a failed build is fatal to openraft's core), and a
  record no newer than the served one is never kept. Lock order: the
  snapshot-record lock, then `shared`. Regressions: `machine::build_races`.
  openraft does not wait for a build when a core shuts down, so
  `Engine::remove_group` drops a group's data under both locks and marks its
  `GroupState` removed (`Group::drop_data`); a build, apply or install still running then fails
  (`refuse_if_removed`) and writes nothing for it. `Engine::remove_group_unless_voter` looks at
  the group's membership once it is stopped, and leaves the data to its next start while
  `Group::counted_voters` names this node. Regressions (`tests/cluster.rs`):
  `a_group_that_counts_this_nodes_vote_keeps_its_data`,
  `an_apply_under_way_as_a_group_is_kept_is_left_to_its_next_start`.
  `Engine::open` deletes every `g<group>-*.snap` file no group's `snapshot`
  record names (a receive or build a crash cut short, a file a crash kept from
  being deleted, a removed group's), before any group starts
  (`machine::clean_snapshot_dir`). Regressions: `tests/snapshot_files.rs`.
  Whoever reads a snapshot file holds a `SnapshotLease` (`leases.rs`: a transfer, a receive,
  whoever called `Engine::snapshot_file` or `Group::sealed_snapshot`, which seals a file of all
  this node applied unless there is one, and fails rather than answer an older one). On the leader
  the group's record keeps the file it names, with or without a lease; a file it names no more, or
  never named, goes with its last lease. A replica that knows another leader
  (`GroupFlags::led_elsewhere`, set by `snapshot_supervisor` through `follow_leader`) keeps none:
  its builds record a point (`StateMachine::record_point`, the record without a file), and what it
  seals or receives goes with its last lease.
  A record whose file is gone is answered as `SnapshotData::Pending`, never `None`: openraft
  stops a leader's core when a follower needs a snapshot and there is none.
  `Connection::seal_first` then asks the follower with an empty append (one that is down costs no
  seal), has the file sealed and answers a timeout, so openraft asks again at once and gets the
  file. One seal runs per group (`GroupFlags::sealing`, which every build openraft starts takes
  too), and `leases::MAX_SEALS` run for followers on a node; none waits for the group's turn while
  it holds one of those places, nor the other way round, so a build waits for no other group. A file
  recorded meanwhile (`GroupFlags::file_recorded`) ends the wait. After
  a failed seal the group tries none for a second, doubled with each failure up to a minute
  (`leases::SealRetry`). openraft does not hear of a seal for a follower, so `Group::snapshot_through` waits
  for both the record and openraft's metrics, and the size-aware cadence counts from the older. The
  next build openraft asks for hands it that file instead of writing another
  (`GroupFlags::reported`), and `Group::sealed_snapshot` (backups) asks for it at once.
  Regressions: `tests/cluster.rs`'s `snapshot_leases`, `machine::seals`, `leases::tests`.
  A group builds a full snapshot every `Config::snapshot_every` (1,000) applied
  entries whatever the state's size (`openraft::SnapshotPolicy::LogsSinceLast`).
  A whole snapshot re-seals the whole state, so a large app re-seals hundreds of
  MB for a few MB of new log. `Config::snapshot_scale_bytes` (on by default,
  `DEFAULT_SNAPSHOT_SCALE_BYTES` = 16 MiB; `None` is the fixed cadence, merod's
  `--snapshot-scale-bytes 0`) makes the cadence size-aware: openraft's policy
  becomes `Never` and the engine drives builds itself (`snapshot_supervisor`, a
  per-engine 1 s loop). A group then snapshots every
  `snapshot_every * clamp(state_bytes / scale, 1, MAX_SNAPSHOT_SCALE)` applied
  entries, where `state_bytes` is the size of its state rows at its last snapshot, kept in the
  snapshot's record, or now if they shrank since (Sizes, below; the file's size for a record an
  earlier release wrote), so a growing state does not put its next snapshot off: a small state keeps the base cadence, a `k`-unit
  state re-seals every `k` intervals (so `k` times less often, capped), at the
  cost of a longer log between snapshots. The log since the last one must also take over
  two budgets (`cut::is_long_after`), once both sizes are known: small entries reach the
  cadence with little log written. `snapshot_due` decides the cadence, on
  the leader only (a follower keeps no file; replicas may differ in this setting),
  and openraft serializes builds, so an extra trigger while one runs is a no-op.
  The 16 MiB default keeps a small state at the base cadence and bounds the
  re-seal to about 16 KiB per applied entry above it (the measurement behind it:
  [docs/design/core-performance.md](../../docs/design/core-performance.md), item 14).
  Regressions: `snapshot_cadence` (the policy math and the default),
  `the_engine_drives_snapshots_when_the_cadence_is_size_aware`,
  `a_replica_snapshots_by_its_entries_alone_only_while_a_size_is_counted`,
  `snapshot_amplification` (the re-seal count, fixed vs size-aware).
- The log is cut by its bytes (`cut.rs`), by each replica for itself, in the same 1 s loop
  (`RpcTarget::cut_log`); openraft's own purge is off (`max_in_snapshot_log_to_keep`). `cut::decide`
  is the whole rule: the budget, the cap, and the `Hold`s, which are the reasons to keep entries
  longer (`Group::next_cut` lists them), each up to its own size of the log. The leader, whose
  snapshot writes a file, takes one for a cut only once the log since the last outgrew the state
  (`file_bytes`). A new reason is one more `Hold`. A follower is sent no file with more than a
  budget of log after it (`cut::fresh_from`): the leader seals a new one first, unless its disk is
  nearly full (`an_old_file_is_sent_while_a_new_one_leaves_the_log_no_room`).
  A backup's hold (`Engine::hold_log`, read with `Engine::applied_entries`) also ends by the
  node's limits (`backup_holds.rs`), checked in the same loop, and alone counts while a size is being
  counted (`cut::decide_uncounted`): a held log is counted there and then
  (`Group::count_held_log`), so its limit always applies. It puts no snapshot off. The read answers
  `LogRead::Cut`, never no entries, where the state here did not come from the entries asked for:
  they are cut, or the `installed` row is after them, missing or of another generation. It answers
  `LogRead::Behind` where nothing is applied, or not as far as the reader is; and the last applied
  index with the entries, which tells a page from the end. A state that a release without the row left
  counts from where it was found at the first start (`machine::load_installed`). `trigger().purge_log`
  goes no further than the snapshot openraft knows. Regressions: `cut::tests`,
  `followers_are_sent_one_new_file_in_place_of_an_old_one`, in `sizes::tests`
  `a_file_with_over_a_budget_of_log_after_it_is_sealed_anew` and
  `a_held_log_is_counted_ahead_of_its_turn_and_cut_at_its_limit`, and in
  `tests/cluster.rs` `every_replica_cuts_its_log_when_the_cadence_is_size_aware`,
  `a_leader_writes_no_file_for_less_log_than_its_state`,
  `a_transfer_holds_the_log_past_its_budget`,
  `a_slow_transfer_holds_the_log_by_the_pieces_answered`, `a_node_joins_though_writes_outrun_its_first_transfer`,
  `a_slow_follower_holds_the_log_until_the_cap`, `a_follower_that_is_down_does_not_hold_the_log`,
  `a_held_log_stays_readable_until_it_is_let_go`,
  `entries_under_a_state_put_in_place_are_not_read`.
- State digests (`digest.rs`): a disk machine's state has a digest, the sum mod 2^256 of
  `SHA-256(label ‖ len(key) ‖ key ‖ value)` over its rows (`StateDigest`), so it depends on the
  rows alone. `StateTx::put`/`delete` move it by the row written less the row replaced
  (`StateTx::replaced`, a failed read fails the batch); `apply` records it after every entry at a
  multiple of `DIGEST_EVERY` (`Applied::recorded`: `DIGEST_KEPT_FOR`, 3 minutes, of them, at least
  `DIGEST_KEPT` and at most `DIGEST_KEPT_MOST`, in memory only) and commits it with the applied
  index (meta row `digest`, `DigestAt`). `StateMachine::open` takes it again from the rows when the
  stored one is not at the applied index (`StateTx::commit` drops it); installs and
  `replace_state*` sum the rows they write. `Group::digests` answers them (the latest
  `DIGEST_KEPT`, none for an in-memory machine) and `Digests::compare` finds the latest index two
  replicas share. `Group::digests_after` answers all it keeps after an index and `installed`, the
  snapshot the state came from (meta row `installed`, 0: every entry applied here; written by an
  install and `replace_state*` with the generation they switch to, so a release without the row
  leaves one that no longer counts). The row also names the last index the state was proven at
  (`Group::note_proven`), dropped when the digest is taken again from the rows. `Group::log_end` answers the last entry of this replica's log
  and, on a leader a majority just answered, the last committed one, without a message. The node
  compares the digests across replicas. Tests: `digest::tests`,
  `replicas_that_applied_the_same_entries_hold_the_same_digest`,
  `a_replica_that_applied_differently_is_told_apart`,
  `a_row_changed_under_a_replica_shows_once_an_entry_rewrites_it`.
- Sizes (`sizes.rs`): `Engine::state_bytes` and `Engine::log_bytes` read a group's `meta` rows
  `state-bytes` (its state rows' keys and values as stored, and the applied index they were
  counted at) and `log-bytes` (its entries' values, and the ids of the last entry and the last
  purged one they were counted over), the numbers `Db::summary` finds by scanning.
  Each moves in the write batch of the rows it counts: an apply with the row each write
  replaces (which the digest reads anyway), an install or `replace_state*` by summing what it
  writes, an append by adding, a truncation by reading what it drops, a purge by reading
  whichever are fewer, the entries that go or those that stay. openraft waits for both in the
  group's core, so neither reads past `CUT_READ_BYTES` (4 MiB): the size is then given up and
  counted again. They are this node's own: in no snapshot, digest or message.
  A store without the rows, with rows that do not decode, or whose rows do not
  match its applied index or its log's ends (an earlier release ran on it), opens at once and answers `None` until `count_sizes` has scanned it
  in the background, one group of the node at a time, over a pinned view while entries go on
  applying. A size that falls below zero is given up and counted again the same way
  (`GroupFlags::recount`), and each snapshot build, which reads every state row, corrects a state
  size that drifted; both log a warning. Tests: `sizes::tests`,
  and `tests/sim.rs` compares both with a scan each time a node stops.
- Node rows: `Engine::put_node_meta`/`get_node_meta` keep rows of the node's own in
  `meta` under group id `NODE_ROWS` (`u64::MAX`, which no group takes), sealed and
  synced like a vote: the node's rollback counter lives in the same store as the
  data, so a copy of the store carries the counter it had.
- Format versions (`format.rs`, `machine::SNAPSHOT_FORMAT`): the store keeps its format in
  the sealed node row `store-format`: 1, or `STORE_FORMAT` (2) once the node keeps records in
  order (`Config::ordered_tags`). `Engine::open` settles it before
  anything else: an empty store is marked, format 1 is raised to 2 before the first ordered row,
  and any other is refused (`OtherStore`,
  the node does not start). 1.0.0 started the numbering again under new markers and was a
  hard cutover: a store that holds the release candidates' row `format` (their formats 0
  to 8) is refused as from a release before 1.0.0, one marked later than `STORE_FORMAT` as a
  later release's (a node rolls forward only), and one with rows and no marker as unmarked.
  Rows follow the setting when a group opens, both ways (`Db::settle_records`). A rollout never meets an
  older store: a new release's nodes start on empty data directories (each release has its
  own K_r) and receive their data by snapshot; only a node restarted in place on an older
  directory (development) is refused. Tests: `format::tests`
  (`any_other_store_is_refused_and_left_as_it_was`).
  A snapshot file's first line is `CALIMERO-SNAPSHOT-V1-<n>` (`SNAPSHOT_FORMAT`, 1, so
  `CALIMERO-SNAPSHOT-V1-1`); any other format is refused by it, not by its frames: a later
  one as a later release's, and a release candidate's file (`CALIMERO-SNAPSHOT-<digit>`,
  their formats 1 to 6), backups included, as from a release before 1.0.0. A row may span
  frames (pieces of `FRAME_BYTES`, the value length's top
  bit marking "continued"): a reader refuses a frame over `MAX_FRAME_BYTES` (64 MiB), and an
  in-memory machine's checkpoint is one row. Regression:
  `machine::large_rows`. A change to any row's shape raises `STORE_FORMAT` (and
  `SNAPSHOT_FORMAT`, since snapshots carry rows) and keeps a reader for the format before,
  or is a declared hard cutover. Tests: `format::tests`, `machine::snapshot_format`.
- Entries are capped at `MAX_ENTRY_BYTES` (1 MiB; `WriteError::TooLarge`): every replica
  stores and applies each one whole. Large content goes to the sealed blob store
  (`Engine::put_blob`/`get_blob`).
- One append carries at most `MAX_APPEND_BYTES` (4 MiB) of the log, and at least one entry
  (`limited_get_log_entries`), and has one heartbeat interval plus its commands' bytes at
  2 MB/s (about 2.7 MB/s on the wire) to be answered (`network::time_for`), `MAX_APPEND_TIME`
  (6.5 s) at most. After a timeout the next append has half the entries and
  twice the time, up to 16 times (`network::shortened`): 64 KiB of small entries stay
  together while the time still grows and are halved after that, down to one, since on a slow
  disk one a round takes too long and on a slow link many may never arrive together. An
  answer, a conflict or higher vote included, takes one such step back, and a refusal or an
  append without entries changes nothing. So after each answer the leader tries one step
  longer: with a backlog on a link that needs shorter appends about every second append times
  out, and a fast link is back at full size after twelve answers at most. The slowest link that still carries a largest entry
  has about 1.8 Mbit/s for it, for one group; several groups with entries that large need
  about 10 Mbit/s. A follower that returns from silence can wait 6.5 s (3.7 s
  when it is small) for the append left open, which also holds the store that long when its engine stops (a node waits
  `STOP_WAIT`, 10 s). A shortened append is safe because a follower names the last entry it
  was sent, never its own log's end, and openraft goes on right after that one. All groups'
  appends to one peer have `MAX_OPEN_APPEND_BYTES` (8 MiB) open at once, since a peer keeps
  every request in one budget and refuses heartbeats too once it is full; the next waits its
  turn in order (`Batcher::turn`), outside its time limit and until `Engine::shutdown` at
  most, and one that takes 4 KiB or less never waits. Appends of 64 KiB or less have
  `MAX_OPEN_SMALL_APPEND_BYTES` (2 MiB) of their own, so a small write does not wait behind
  large ones. After timeouts an append takes up to 16 times its size of that room, one of
  64 KiB or less up to 4 times, so that fewer share a slow link. Tests: `tests/large_appends.rs`,
  `network::append_time`, `network::append_room`, `store::append_size`.
- Heartbeats travel batched per peer, always (`network::Batcher`): openraft's own
  heartbeat timer is off in every group (`enable_heartbeat: false`), and one engine
  ticker (`heartbeat_ticker`, every `heartbeat_ms`) triggers every group's heartbeats at
  once (`RpcTarget::tick`); the burst to a peer waits up to `HEARTBEAT_BATCH_WINDOW`
  (5 ms) to coalesce and goes in one `Transport::send_batch` of at most
  `MAX_HEARTBEATS_PER_BATCH` (1024). Only the tick's heartbeats wait: once it has decided on
  every group, the ticker opens a burst for those it ticks (`HeartbeatPacing::begin_burst`, until
  its next firing), and such a group's first empty append to a peer within it waits the window.
  Any other is a read-index confirm or a commit notice, which openraft sends as empty appends
  between ticks, and goes at once: a later one
  from the same group in the same burst (`Queues::holds`), or one from a quiet group, which
  sends no heartbeat. The
  burst is the whole interval, not a grace after the tick: each group's core sends its
  heartbeat on its own task, so with thousands of groups they arrive tens of ms after the
  tick (a 10 ms grace sent 3,577 messages a tick to one peer at 5,000 idle groups; now 15).
  So idle heartbeats still batch (about one message per peer per tick up to some thousand groups) but a
  write no longer pays the batching delay once per read-index round, nor does the first write or
  strong read of a quiet group (`tests/quiet.rs`,
  `a_quiet_groups_first_read_and_write_wait_for_no_batch`). A batch is sent
  again item by item only to a peer that has no such route (a release before it, which
  keeps its leaders this way through a rollout) or answers another number of items; one
  the peer refuses, or that does not reach it, fails for each item, and the next tick
  sends the next. `Engine::handle_rpc_batch` takes one. Cadence:
  openraft's timer fires every 300 ms (it checks `heartbeat_ms` only on its tick,
  1.5 × `heartbeat_ms`); the ticker every 200 ms, against `election_min_ms` 1200: more
  often, never less. Regression (`tests/heartbeats.rs`):
  `batched_heartbeats_keep_every_leader_and_fall_back_when_a_peer_refuses_them`
  (batched, then a peer refusing batches, then taking them again: no group changes
  leader or term; without the item-by-item fallback it fails).
- Quiet groups (`quiet.rs`, [design note](https://github.com/calimero-network/core/blob/master/docs/design/quiet-groups.md)), off until
  `Engine::set_quiet` (the node turns it on with its cluster version): a leader whose group's
  log has not grown for `QUIET_AFTER` ticks, applied in full and matched by every follower,
  sends each follower a `Quiet` notice (`RpcRequest::Quiet`, batched per peer); a follower
  that knows the same leader, term and last index turns the group's elections off
  (`runtime_config().elect(false)`) and says yes, and once all have, the ticker skips the
  group. An empty append from that leader (a read-index confirm) leaves a follower quiet;
  any other message for the group wakes it (`Quiet::touch`), and the leader's tick wakes it
  when its log grows, or sends `Wake` when its core stopped or it no longer leads. Liveness:
  a node that leads quiet groups sends each of their members one `Alive` a tick
  (`quiet::ALIVE_GROUP`); a follower that hears nothing from a quiet group's leader for
  `election_max_ms` wakes every group it quieted, and `Alive` carries the sender's start
  time, so a leader that sees a follower restarted wakes the groups they share before its
  fresh cores campaign. A leader knows a follower's start time before it sends it a `Quiet`
  (it asks with an `Alive` when it does not), so a restart of a quiet group's follower
  always shows. openraft's CheckQuorum refuses a write on a leader whose last quorum
  acknowledgement is older than `election_timeout_max`, which a silent leader's is, so a
  write or membership change first runs one confirmation round when it lapsed
  (`Group::renew_quorum_if_lapsed`). The ticker also skips every group this node does not
  lead (a follower's core ignores the trigger). Regressions (`tests/quiet.rs`):
  `idle_groups_go_quiet_keep_their_leaders_and_wake_on_a_write` (the write failed with
  `NotLeader` before the renewal), `a_silent_leaders_quiet_groups_elect_new_leaders`,
  `a_restarted_follower_does_not_start_elections_in_quiet_groups` (without the restart check
  the restarted node took a group over),
  `a_group_goes_quiet_once_its_followers_starts_are_known`; (`quiet.rs`)
  `a_follower_that_restarts_while_its_group_waits_for_answers_keeps_it_awake`. Bench: `HEARTBEAT_QUIET=1` (below).
- Network: `Transport` trait; the node supplies an attested channel, tests an in-memory one.
  openraft takes the sender an RPC names (`vote.leader_id`) on trust and a
  follower accepts an append from any node with a higher term:
  `RpcRequest::sender` names it so the node checks it against the identified
  caller and the group's members before `handle_rpc`.
- Leader transfer, off until `Engine::set_transfer_leader` (the node turns it on as it
  starts reconciling): a leader that a committed membership removes waits 150 ms
  (openraft's `removed_leader_step_down`) and sends its voters `RpcRequest::TransferLeader`
  (`Connection::transfer_leader`); the most caught-up one is elected at once, rather than after
  an election timeout. While off, the connection answers `Unreachable` and openraft hands
  nothing on. `Group::transfer_leader` asks a voter that answers and holds the log
  (`Group::led_by_another` waits for the new leader), and a node about to stop takes no lead
  (`Engine::take_no_lead`). Such a vote does not wait for the old leader's read lease, so a
  leader drops its lease before it asks (`LeaseSlot`), and one voted out takes none.
  Regressions (`tests/lease.rs`): `a_leader_that_handed_its_lead_on_answers_no_strong_read`,
  `a_leader_voted_out_takes_no_lease`, `a_hand_over_that_fails_leaves_no_lease_and_a_group_that_elects`;
  (`tests/cluster.rs`): `a_node_about_to_stop_takes_no_lead`, `a_removed_leader_hands_leadership_on`,
  `a_removed_leader_sends_no_transfer_while_it_is_off`.

Tests: `cargo test -p calimero-log` runs a 3-node cluster in one process
(replication, failover, restart from disk, a lost or older commit index, learner catch-up, no plaintext in snapshot files,
a disk machine restarting without replay, a ~6 MiB state streamed to a new node),
the store format (`format::tests`), and a seeded fault simulator (`tests/sim.rs`, two groups on each node:
writes, crashes losing what no sync covered, restarts, partitions, dropped and delayed
messages, snapshot builds and log purges; then no acknowledged write lost, strong
reads see them, every replica's digest equal at one index, and each stopped node's kept
sizes equal to a scan). One test per seed in
`ci_seeds!`; `SIM_SEED`, `SIM_RUNS` and `SIM_TRACE` replay, widen and print
(docs: contribute/testing, "Seeded faults").

Bench: `cargo bench -p calimero-log --bench log` (`benches/log.rs`): a proposal
appended, committed and applied on one group, on 1 node and on a 3-node group
over the in-memory transport, 1 and 64 in flight (64 only queue behind the
propose lock; an append takes no leadership round); 64 `Group::write`s in flight
(the system group's path, straight to openraft's `client_write`: openraft 0.10 merges
queued appends into one storage append, up to `max_append_entries`); and one RocksDB write
synced and unsynced on the same disk, the unit a commit's latency is made of.

Bench: `cargo bench -p calimero-log --bench heartbeats` (`benches/heartbeats.rs`):
1, 100 and 1,000 idle groups (`HEARTBEAT_GROUPS`, any list) on 3 engines, all led by
node 1, on `Config::default()`; it prints the messages node 1 sends one follower per
second and per heartbeat interval, the heartbeats each carries, and the process CPU per
Raft message. Batched, a peer gets about one message per 200 ms tick (1.2 at 1,000
groups, ~800 heartbeats each; 15 at 5,000); before batching, one per shared group per
300 ms (663 per 200 ms at 1,000 groups). At 10,000 groups on three engines in one
process (30,000 Raft cores) the cores fall behind the ticker and it degrades (700 a
tick); the process holds about 76 KB per group per engine. With `HEARTBEAT_QUIET=1` the
groups go quiet first: one message per peer per tick (an `Alive`) and no heartbeat at any
group count, and the process's CPU over the window falls from 0.43 / 2.28 / 3.48 cores at
1,000 / 5,000 / 10,000 groups to 0.03 / 0.12 / 0.25 (0.47 at 20,000).
Routing a message is a hash lookup here (`Engine::handle_rpc`) and in the node
(`SystemMachine::app_of_group`), so the CPU per message stays flat with the
groups.
