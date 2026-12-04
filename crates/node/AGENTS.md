# calimero-node (the inside of `merod`)

The node: an attested TEE node that hosts the cluster's system group and the app groups placed
on it. This crate is the library; the `merod` binary (`crates/merod`) turns its configuration into
a `Config` and calls `run`, and `meroctl` (`crates/meroctl`) is its command line.

This file is the mental model: what must stay true, where each part lives, and where to read
more. The design and its reasons are in the protocol chapters
(`docs/src/content/docs/protocol/`); each ends with **In `calimero-node`**, which names the code
that implements it. A module's own detail is in its `//!` doc. Read
[architecture](../../docs/src/content/docs/contribute/architecture.mdx) for how the crates fit.

## Mental model

- **One Raft log per app** (`calimero-log`). Each app instance is its own group; the system group
  is group 1. A node hosts the groups placed on it and forwards the rest.
- **The leader executes, followers apply the diff.** The leader runs the WASM call and appends
  `{ call, outcome { result, diff, events } }`; followers apply the diff and never re-execute.
- **`base_index` refuses a stale diff.** An entry names the app's last entry it built on
  (`AppState::last_index`); a deposed leader's entry commits as a no-op `conflict`, and
  `Node::call` runs the call again.
- **One engine** (`types::Executor`). An app is a `calimero:app` component (built with
  `calimero-sdk`) on wasmtime, through the host core (`node/component.rs`, `component.rs`). The
  executor is fixed when the app is created and recorded in its group's state.
- **SDK 0.12 apps (wasmer) are gone.** A core-module bundle is refused `400 UNSUPPORTED_BUNDLE`;
  an existing wasmer app is listed and deletable, every other route answers
  `410 UNSUPPORTED_ENGINE`, and its log entries apply as no-ops (`AppMachine::unsupported`).
  `Executor::Wasmer` stays only so records written before still read (no executor = wasmer).
- **The system group** (group 1; its state and rules are `calimero-control-plane`'s, re-exported as
  `system`, which `system.rs` here runs in the log) holds the fleet, app directory, bundles and
  releases, accounts and credentials, organizations, teams, invites and used proofs.
- **The system state is tables** (`crates/control-plane/src/system/rows.rs`; [storage](../../docs/src/content/docs/protocol/storage.mdx),
  "The system group's tables"): `calimero-collections`' tables, maps, sets and cells over the
  group's rows (`rows::Store`, the collections' `Store`), the layout an app's state has.
  `SystemState` is a disk machine's state like `AppMachine`'s: the collections that grow with
  people (`accounts`, `activity`, `credentials`, `refresh`, `rotated_refresh`, `used_proofs`, `revoked_at`) are
  `Rows`, a
  `Table` each with the indexes its `rows::Collection` declares (`refresh` by account and by
  session, `rotated_refresh` by session in exchange order and by expiry, `credentials` by
  account, `used_proofs` by expiry, `revoked_at` by when), read from the store (`get`
  answers an owned value; `get_mut` and `entry` answer a guard that writes back as it drops;
  `iter`/`keys`/`values` scan; `find` reads an index range); the fields that grow with
  organizations, apps, invites and bundles are `TrackedMap`/`TrackedSet`, held decoded (read
  through `Deref`, changed through their own methods, which note each key's value before) and
  stored one row per key, so an entry writes only the keys it changed; `orgs` keeps each
  organization's members, capabilities and member metadata in maps of their own
  (`system::OrgRows`), so a membership change writes the member's row; fixed-size settings are
  `Tracked`, one `Cell` row each, rewritten when an entry took it through `DerefMut` and its
  bytes changed (so assign through `*`: `*s.next_group += 1`). An entry's writes stay in the
  store's `pending` rows until the batch commits (`Machine::committed`, the control plane's
  `SystemMachine::committed`): the entry and the
  later entries of its batch read them there; `apply` writes the maps and fields into the
  store and hands every changed row to the `StateTx` as it ends (`SystemState::flush`, through the
  node's `LogTx`), and a
  read fault (`rows::Store::take_fault`) fails the entry. A state with no group
  (`SystemState::default()`, a unit test's, a backup read whole) keeps every row in its store's
  `pending`: one code path. `Clone`, `to_rows` and `from_rows` copy every row. Snapshots stream
  the rows, installs work, digests are compared like an app group's. Regressions
  (under `crates/control-plane/src/`): `system/rows_tests.rs` (each shape round-trips; a membership change writes two rows; revoking
  an account's sessions reads only theirs), `system/prop_tests.rs` (batches committed, a
  replica restored from copied rows), `tests/it/cluster/system_group.rs`'s
  `a_restarted_node_reads_its_system_state_from_its_rows_without_replaying` and
  `a_lagging_system_replica_installs_a_snapshot_of_roots_rows`.
- **An app group's own records are tables** (`component/tables.rs`; [storage](../../docs/src/content/docs/protocol/storage.mdx),
  "An app group's tables"): actions, the xcall outbox and dead letters, compute runs, pipeline
  runs and their keys, step items, step-run proofs, job reports and attestations and the step
  cache are `calimero-collections` tables (`AppTables`, a `rows::Store` over the group's hidden
  rows under `rows::TABLES`, `Store::hidden`), so the disk shows no id and no order. The store
  holds the group's table keys in memory to read a range in order (`runs` by pipeline run and
  step, so cancelling a step reads its runs only; a step's items as one key range; the step
  cache's oldest entry as the first of its `age` index). An entry's writes stay pending until
  the batch commits, as the system state's: `AppMachine::apply` hands them to the batch
  (`AppTables::flush`, a read fault fails the entry), `committed` lets them go, `restore` opens
  the tables again, and a fork (`AppMachine::fork`) shares the key set by copy. Each table
  writes its layout's version row with its first write; a group whose table holds another
  version than `tables::VERSIONS` names is refused as it opens, naming the table. Idempotency
  records, blob records, run scopes and the app's own keys stay hidden rows of their own tags.
  Regressions: `component/tests/pipelines.rs`'s `stopping_a_step_reads_none_of_another_steps_runs`,
  `component/tests/runs.rs`'s `a_table_at_another_version_is_refused_as_the_group_opens`.
- **The log decides authority.** System commands carry their `actor` and their proof; `apply`
  judges them on every node, so a node that only sees the log cannot forge a decision
  (the control plane's `proof.rs` and `system::authorize`).
- **`Area` dispatch.** Each `SystemCmd` belongs to one `system::Area` (`SystemCmd::area`,
  exhaustive). Its proof is judged in `system/<area>.rs`'s `authorize` and it applies in that
  module's `apply`, and the `SystemState` queries only that area calls are in an
  `impl SystemState` block of the same module; `system.rs` keeps the state, the rules and
  queries shared by several areas or read from outside `system/`, and the two dispatchers.
- **Refusals carry their kind** (`system/rejection.rs`). A refusal is a `Rejection`: a
  `RejectionKind` and a message. The status and code a client sees come from the kind, never from
  the wording.
- **Routing** (`node.rs`). System writes go to the system leader; calls and strong views go to
  the app's leader (a strong view may run on a replica that applied the leader's read index).
- **Peer channels are attested.** Nodes talk over sealed channels (`internal/*`) whose key is
  attested like any client's, plus the cluster secret (an HMAC of K_c).
- **Peer identity.** A channel names its node (`x-calimero-node`); `Node::identify_peer` attests
  that node's registered address itself and takes the claim only if the quote names the key.
- **The inbound gate.** `api::peer` admits a peer route only for a node whose attested release
  is approved for the app (`caller_may_hold`); a Raft message also needs its sender to be a
  member of the group. Outbound bytes go only to peers `Node::may_send` allows.
- **Raft addressee.** Every Raft message names its `target`; any other node refuses it
  `421 NOT_ADDRESSEE`, so a message that reaches a reused address moves no term or log.
- **Strong views share their rounds.** Strong views of one app that arrive together share one
  read-index round (`Node::app_read_round`, `ReadRounds::round`), never one begun before they arrived.
- **Access is judged fresh.** A credentialed or gated request reads the system state at a read
  index (`Node::sys_fresh`), so a removal committed on another node holds at once.
- **Idle groups go quiet.** From the cluster version that brings `QuietGroups`
  (`Node::reconcile` calls `Engine::set_quiet`), an idle group whose followers caught up stops
  heartbeating until it is written to (calimero-log's `quiet`); `internal/raft` takes a node's
  `Alive` notice on its sender alone, and `internal/raft/batch` carries `Quiet` and `Wake`
  notices judged as a heartbeat of their group. `calimero_raft_quiet_groups` counts them.
- **An organization without a copy is asked of its leader.** Once the cluster version brings
  `TenantsOnReplicas`, a node that holds no copy of an organization reads a governance
  standing from its tenant group's leader (`internal/org-read`, `node/org_read.rs`), found
  through root's `group_voters`; the answer is `Org::as_seen_by` the accounts asked about.
  Every other route naming such an organization or one of its apps is relayed whole to a node
  that holds it (`api/relay.rs`), which judges it; a relayed request is never relayed on.
- **One request per leader.** A follower asks a leader about every group it leads in one
  `internal/read-index` (`Node::leader_index`, `node/read_index.rs`), and a leader shares one
  confirmation among the peers asking (`led_read_index`); each index is still from a round begun
  after the request arrived. A peer that answers `404` is asked group by group.
- **Entry format** (`component::ENTRY_FORMAT`, 3). An app entry is its format as one byte (a
  CBOR integer below 24), then the command as CBOR (`component::encode_entry`,
  `decode_entry`), adjacently tagged (`{ "op": <name>, "args": <its fields> }`, the name first,
  so it decodes in one pass; system entries alike); format 2 (fields beside `op`) and a JSON
  entry (format 1, `{` first) are from before the cutovers. An entry this
  release cannot decode, or of another format, stops the group on that replica
  (`StateTx::fail`), never a partial or skipped apply. A release that raises the format writes
  it only once every replica of the group reads it, or declares a cutover.
- **Everything stored is CBOR** (`calimero_control_plane::stored`, re-exported as `stored`, through `calimero-cbor`): `stored::row` for a row
  a replica writes on its own (an app's head and events, idempotency, blob, run, proof and
  pipeline records, the system state's rows), deterministic so replicas hold the same
  bytes; `stored::entry` for a log entry (app and system: `system::encode_cmd`,
  `decode_cmd`), its maps in their own order. The HTTP API, peer RPCs and apply's answers stay
  JSON. A decode error is logged by kind (`log_safe::cbor`), never its words.
- **Stored formats** are `calimero-log`'s (`STORE_FORMAT`, `SNAPSHOT_FORMAT`); a change raises
  the version and keeps a reader for the old one.
- **Feature gates** (the control plane's `system/cluster_version.rs`). An entry shape an older release cannot apply
  alike is a `Feature` with the release it ships in; `Node::sys_write` refuses it
  `409 FEATURE_NOT_ACTIVE` below the logged cluster version, which the system leader raises once
  every node supports it.
- **Apply reads only the log.** Apply judges an entry by the cluster version logged before it
  (`SystemState::cluster_brings`) and by the entry's own time, never a node's clock, so a log
  replays the same on every replica.
- **Earlier rules replay as they applied.** Flags such as `owner_in_org` or `close_drops_below`
  name the rule an entry was judged by; from the `RequireCurrentRules` mark on
  (`SystemState::current_rules_from`) apply holds every entry to the current rules.
- **Runs leave the async workers.** A WASM run inside a group's proposal lock goes through
  `node::off_workers` (`block_in_place`), so Raft heartbeats and HTTP keep their workers.
- **Logged runs hold no read lock.** `Group::propose_led_staged` reads the applied state, drops
  the lock, then runs the guest; an entry that commits meanwhile makes the run a `conflict`.
- **Calls overlap their commits.** Once the logged cluster version brings `PipelinedCalls`, a call
  builds through `Group::propose_pipelined` on a fork of the app's machine (`AppMachine::fork`)
  with the calls in flight applied ahead; its entry carries `CallEntry::base_digest`, and apply
  answers `conflict` on any other state digest, so `Node::call` runs it again. A run built
  ahead calls no other app and sends no outbound request (`RunExtras::ahead`): the first try
  makes the build answer a reply, and the call is built again on the applied state.
- **Disk work leaves the async workers.** Every store write goes through `node::disk::Disk`
  (`Node::disk()`); `crates/node/clippy.toml` disallows the direct `Engine` writes elsewhere.
- **Bundles are blobs, not log entries.** WASM and `.mpk` bytes sit in the sealed blob store on
  a majority; the log records their hash. Entries stay under `calimero_log::MAX_ENTRY_BYTES`.
- **Operator logs carry no user data.** `info!`, `warn!` and `error!` name ids, kinds, codes and
  counts only; an error's words go through `log_safe`. `scripts/check-no-user-data-at-info.py`
  enforces it.

## Module map

All paths are under `src/`. Each file's `//!` says what it owns; this is the index.

- **Process and wiring**: `lib.rs` (`run`, `Config`, background loops), `node.rs` (`Node`: groups,
  routing, peers, forwarding), `local.rs` (`merod local`), `inspect.rs` (`merod inspect`),
  `testing.rs` (test hooks, feature `testing`).
- **System group**: its state and rules are the
  [`calimero-control-plane`](../control-plane/AGENTS.md) crate (`crates/control-plane/src/`:
  `system.rs` (state, shared rules and queries, dispatch), `system/<area>.rs` (one per `Area`:
  `fleet`, `packages`, `apps`, `compute`, `accounts`, `sessions`, `recovery`, `approvals`,
  `deployments`, `sign_up`, `orgs`, `updates`; each holds its commands and the queries only it
  calls, and `sessions` also owns its tables (`SystemState::sessions`); each
  area's unit tests in `system/tests/<area>.rs`, beside `refusals.rs` and `shared.rs`, their
  helpers in `system/tests.rs`), `system/cluster_version.rs`, `system/routing.rs` (derived
  indexes for Raft admission), `system/effects.rs`, `proof.rs`, `types.rs`, `stored.rs`,
  `origins.rs`, `secrets.rs`, `limits.rs`), re-exported here under the same paths. Here:
  `system.rs` (the control plane's `SystemMachine` as a `calimero_log::Machine`, `LogRows` and
  `LogTx` over the group's rows, the effects channel), `types.rs` (the clock, the app host's
  caller and audience, `require_app_component`), `membership.rs`, `placement.rs`.
  `system/shard.rs` (control plane) is the sharding routing layer — `ShardId`, `Scope`,
  `SystemCmd::scope()`, `shard_for`, `flipped` and the tenant and session group id ranges:
  the system group is a root group, one tenant group per organization and
  `SESSION_SHARDS` session groups, each on three voters placed across the fleet once the
  cluster version brings `PlacedSystemGroups` (`placement::family_voters`,
  `Node::tend_placed_voters`; below it, on the system voters), every other system member a
  learner; a node is drained (`DrainNode`) before it is removed; `system/tenant_sync.rs` (control plane) keeps
  a tenant's replica of root's records and root's mirror of each tenant
  ([design note](../../docs/design/system-group-sharding.md)).
- **App groups**: `app.rs` (`AppMachine`), `component.rs` (entries and apply),
  `component/` (`action`, `blobs`, `runs`, `pipelines`, `proofs`, `step_cache`, `search`, `tables`,
  `xcall`), `idempotency.rs`.
- **Running components**: `node/component.rs` (calls, views, actions, xcalls), `node/engines.rs`
  (`Engines`: the app and compute wasmtime engines and the components prepared on them),
  `action_streams.rs` (an action's live answer, in memory),
  `node/component/{files,uploads,compute}.rs`, `node/component/compute/` (driving compute
  and pipeline runs), `compile.rs`.
  A view that answers `bytes.answer-stream` is served by `api/view_stream.rs` (a record, the segments, a trailer;
  at most `MAX_CONCURRENT_STREAMS` at once, a share each for an account, an app and callers without an account (per app and on the whole node), sent in 256 KiB chunks, a stalled or too slow reader dropped); `Node::view` refuses such an answer, `Node::view_streamed` passes it on.
  `api/app_export.rs` serves `POST /apps/{app}/export` (the app's state and files as one stream whose record carries a manifest, from one snapshot; one at a time per app; the owner or an organization admin with a passkey step-up, never an API key) and `/export/{ref}` (the owner and members, a pipeline key held to its files by `reach_file`), running no app code and ignoring the egress switch, and logs each export through these two routes in the export log (`GET /apps/{app}/export/log`), apart from the egress log; a stream asks again every `EGRESS_RECHECK` whether its caller still may export.
  `api/public_views.rs` serves a view marked `public_view` to anyone at `GET /apps/{app}/public/{method}`, in the clear (a middleware outside the sealed channel and CORS) and over the sealed route: the anonymous caller runs it through `ViewRequest::public_view` once the release declares `bytes.egress` and the owner has it on, a stream goes out as its bytes alone (`view_stream::serve` with `raw`) and is logged as `public`.
- **HTTP API**: `api.rs` (router, `principal`, `gate`, shared helpers), `api/<area>.rs` (one per
  area, each with its `routes()`), `api/openapi.rs` (`docs/public/openapi.json`),
  `api/limits.rs` (`ApiLimits`: the node-local export, sign-up, visitor and unknown-API-key
  limiters),
  `error.rs`, `metrics.rs`, `consent_page.rs` and `consent_page/`, `app_host.rs` (frontends),
  `origins.rs` (new registrations; the rest is the control plane's), `presence.rs`, `watch.rs` with `api/watches.rs` (live views: watch streams
  on `/apps/{app}/events?watch=true`, each watch's read set checked against every applied
  diff through `AppMachine::changes_tx`, and a view that read the directory
  re-run only on an applied system entry that may change a fact it read (the control plane's `system/effects.rs` classifies each command; an unclassified one touches every such view), a clock reader on every app entry and a blob reader on a blob change; watches of the same view, arguments and caller share one run per state, at most `MAX_CONCURRENT_RERUNS` at once and `MAX_RERUNS_PER_SEC` a second, past which a watch waits a longer interval; the holder is judged on each system entry that is not a token refresh and
  before each frame; the new answer is pushed as `view-result` (first change at once, then
  at most once per the watch's interval (the view's `watchIntervalMs`, default 1 s; a
  client's `intervalMs` can only lengthen it, `watch::interval_of`), skipped when its hash
  is unchanged, a bare
  `view-changed` over `MAX_PUSHED_ANSWER_BYTES`)).
- **Packages and releases**: `packages.rs`, `packages/pipelines.rs`, `runtime.rs`,
  `node/runtime.rs`, `report.rs`, `egress.rs`.
- **Upgrades**: `node/cluster_version.rs`, `node/auto_updates.rs` (`AutoUpdates`: the passes'
  due time, turn and memory), `node/restore_points.rs`,
  `api/upgrades.rs`, `api/update_policies.rs`, `api/undo.rs`.
- **Peers**: `node/peers.rs`: `Peers` owns the channels to peers and their attested releases,
  the callers identified, the session issuers attested and the attestations under way; the
  `Node` methods beside it reach peers (`peer_post`, `peer_raw`, `peer_stream`), identify callers
  (`identify_peer`) and attest session issuers (`session_issuer`, `warm_issuers`).
- **Keys and attestation**: `kms.rs` (K_r), `cluster_key.rs` (K_c), `signing_key.rs` (receipt
  key), `attest.rs` (quotes), `rollback.rs`, `peer_tls.rs` (every client to peers, job nodes
  and attestation fetches: `calimero-utils-tls` over the web roots and `--tls-extra-roots`,
  offering `X25519MLKEM768` first).
  The receipt key's seed and the cluster identity's are each also a hybrid `ed25519+ml-dsa-65`
  key (`Node::receipt_hybrid`, `backup::cluster_identity_hybrid`). Every node is post-quantum
  only ([1.0.0-rc.41: post-quantum only](https://calimero-network.github.io/core/operate/compatibility/#100-rc41-post-quantum-only)):
  it issues and takes only v3 session tokens, refuses a peer attestation without a hybrid key,
  names `identityHybrid` in `GET /ops/cluster`, binds `receiptKeyHybrid` / `clusterIdentityHybrid`
  in every receipts / orchestrator attestation, and signs every receipt, pipeline receipt and
  account proof hybrid (`hybridSignature`); the leader sends `x-cluster-hybrid-signature` to job
  nodes, which require it. Verified session tokens are held in `Node::verified_sessions`.
  Design: [Hybrid session tokens](https://calimero-network.github.io/core/protocol/identities/#hybrid-session-tokens).
  The classic forms are refused at the API or the handshake: `POST_QUANTUM_REQUIRED` for an
  X25519 backup key (`api/backup_keys.rs`'s `checked`), an Ed25519 recovery key or v1 recovery
  signature (`api/recovery.rs`, `api/orgs.rs`'s `create_org`); `HYBRID_SIGNATURE_REQUIRED`
  (`packages.rs`'s `verify_sync`, from `calimero_bundle::HybridSignatureRequired`);
  `BAD_RECOVERY_FILE` for a format-1 recovery file. Apply takes only the hybrid forms too
  (`system::backup_key_fits`, `system::recovery_key_of`). Tests:
  `tests/it/post_quantum_required.rs`, `tests/it/hybrid_signatures.rs`.
- **Storage, blobs and files**: `files.rs` and `files/wrap.rs`, `node/blob_guards.rs`,
  `node/segments.rs`, `node/disk.rs`, `backup.rs`, `node/restore.rs`, `recovery_disk.rs` and
  `node/recovery_disk.rs`, `node/digests.rs`.
- **Job nodes**: `job_node.rs` and `job_node/`, `job_wire.rs`, `node/job.rs` (`JobNodes`: the
  remembered attestations, the replicas-current flag and the transfer and control places).
- **Accounting and logs**: `usage.rs`, `log_safe.rs`.

## Where to look

| Subject | Design | Code |
| --- | --- | --- |
| Write path, leader races, async workers | [write-path](../../docs/src/content/docs/protocol/write-path.mdx) | `node.rs`, `node/disk.rs` |
| Fresh reads, strong views, search | [reads](../../docs/src/content/docs/protocol/reads.mdx) | `node.rs`, `component/search.rs` |
| Placement, membership, replica moves | [replication](../../docs/src/content/docs/protocol/replication.mdx) | `placement.rs`, `membership.rs` |
| Peer channels, the gate, Raft addressee | [networking](../../docs/src/content/docs/protocol/networking.mdx) | `api/internal.rs`, `system/routing.rs` |
| System commands and proofs | [system group](../../docs/src/content/docs/protocol/system-group.mdx) | `crates/control-plane/src/system.rs`, `proof.rs` |
| Sessions, ceremonies, refresh | [sessions and authority](../../docs/src/content/docs/protocol/sessions-and-authority.mdx) | `api.rs`, `api/auth.rs` |
| Passkeys, recovery, origins | [identities](../../docs/src/content/docs/protocol/identities.mdx) | `api/passkeys.rs`, `origins.rs` |
| Governance, approvals, deployers | [governance](../../docs/src/content/docs/protocol/governance.mdx) | control plane's `system/approvals.rs`, `system/deployments.rs` |
| Orgs, teams, grants, guests, links | [organizations](../../docs/src/content/docs/protocol/organizations.mdx) | control plane's `system/orgs.rs`, `api/public_links.rs` |
| Packages, instances, deployments, units | [applications](../../docs/src/content/docs/protocol/applications.mdx) | `packages.rs`, `api/apps.rs` |
| Upgrades, cluster version, policies, undo | [upgrades](../../docs/src/content/docs/protocol/upgrades.mdx) | control plane's `system/updates.rs`, `node/auto_updates.rs` |
| The consent page | [consent page](../../docs/src/content/docs/protocol/consent-page.mdx) | `consent_page.rs` |
| Component runs, actions, outbound | [execution](../../docs/src/content/docs/protocol/execution.mdx) | `node/component.rs`, `component/action.rs`, `action_streams.rs` |
| Secrets, the cluster operator's secrets and their grants | [secrets](../../docs/src/content/docs/protocol/secrets.mdx) | `system/deployments.rs`, `api/ops.rs`, `Node::outbound_for` |
| Xcalls and delegation | [xcall](../../docs/src/content/docs/protocol/xcall.mdx) | `component/xcall.rs` |
| Blobs and files | [blobs](../../docs/src/content/docs/protocol/blobs.mdx) | `component/blobs.rs`, `node/component/files.rs` |
| Compute, job nodes, pipelines | [compute actions](../../docs/src/content/docs/protocol/compute-actions.mdx) | `component/runs.rs`, `job_node.rs` |
| Quotes, receipts, peer trust | [TEE attestation](../../docs/src/content/docs/protocol/tee-attestation.mdx) | `attest.rs`, `signing_key.rs` |
| K_r and K_c | [encryption](../../docs/src/content/docs/protocol/encryption.mdx) | `kms.rs`, `cluster_key.rs` |
| State on disk, backups, recovery | [storage](../../docs/src/content/docs/protocol/storage.mdx) | `backup.rs`, `recovery_disk.rs` |
| Quotas and limits | [limits](../../docs/src/content/docs/protocol/limits.mdx) | control plane's `system.rs` (`Quotas`) |
| Presence | [presence](../../docs/src/content/docs/protocol/presence.mdx) | `presence.rs` |
| Metrics, usage, operator logs | [observability](../../docs/src/content/docs/operate/observability.mdx) | `metrics.rs`, `usage.rs` |
| Ops reports and placement read | [admin API](../../docs/src/content/docs/operate/admin-api.mdx) | `report.rs`, `api/ops.rs` |
| Old data and API removals | [compatibility](../../docs/src/content/docs/operate/compatibility.mdx) | `api-deprecations.toml` |
| Tests, scenarios, the process suite | [testing](../../docs/src/content/docs/contribute/testing.mdx) | `tests/` |

## Rules a change must not break

1. **Determinism.** Apply reads only the entry, the state and the logged cluster version; no
   clock, no peer, no other log. A leader may measure or fetch, then logs what it saw.
2. **Gate new log shapes.** A new system or app command, or a field that changes what one does,
   is a `Feature` named in `SystemCmd::features`, never proposed below the cluster version.
3. **Keep old entries replaying.** An entry an earlier release logged applies as it did; a new
   rule is a flag the API sets, or a mark in the log, never a silent change of `apply`.
4. **Raise a format, keep its reader.** `ENTRY_FORMAT`, `STORE_FORMAT` and `SNAPSHOT_FORMAT` move
   with a reader for the old shape and a test that reads it, or a declared hard cutover.
5. **Judge authority twice.** The API refuses before it asks for a passkey or a signature, and
   `Node::sys_write` refuses what `system::prejudge` finds `apply` would refuse before it proposes
   it; `apply` judges the same rule again on every node.
6. **Identity from proofs.** A caller is who its credential or signature says, never a field.
7. **Bound every input.** Each input from outside has a named limit constant, checked before the
   costly work.
8. **Nothing slow on the async workers.** WASM runs go through `off_workers`, store writes
   through `Disk`, quotes and compiles through their bounded pools (`attest::Quoter`,
   `compile::Compiler`).
9. **No user data at `info` and above.** Log what the node names; use `log_safe` for errors.
10. **Reserved methods stay the node's.** `__*` methods run only for a `CallRequest::host` the API
    built; `/intents`, `/views`, xcalls and follow-ups refuse them.
11. **Raft addressee transition.** A Raft message without `target` comes from a peer on rc.4 or
    earlier: this release accepts it, counts it in
    `calimero_raft_misaddressed_total{reason="no_target"}` and warns once per
    `api::NO_TARGET_WARN_EVERY`. Make `RaftBody::target` required only once that count is zero
    on every node.
12. **An app's log pins what it runs.** The bundle and compute component a run uses are the ones
    its group's own log names (`ComponentHead`), never the system record, which another log moves.

## Commands

```bash
cargo test -p calimero-node                         # 3-node clusters in process, sealed, real WASM
cargo test -p calimero-node --test it cluster::     # the integration tests are one binary, `it`
cargo test -p calimero-node --test it component_cluster::calls::end_to_end -- --exact --nocapture
cargo test -p calimero-node --test auto_updates -- --test-threads 1
cargo test -p calimero-node --test scenarios [-- FILTER]   # every scenario file
python3 -I crates/node/tests/fault/suite.py [--only NAME,..]  # the process suite
python3 -I crates/node/tests/fault/compute_e2e.py        # compute end to end, as processes
cargo bench -p calimero-node --bench cluster_throughput -- --secs 15 --out cluster.json
cargo bench -p calimero-node --bench request_latency -- --nodes 3      # each request's latency, then writes/s at 1,4,16 writers
cargo bench -p calimero-node --bench scale_load -- --orgs 100 --users 1000   # many orgs and people; --urls for a real cluster
cargo run -p merod -- local                          # dev cluster: 3 nodes on :2501-2503
cargo run -p merod -- --node n1 inspect              # a stopped node's store
```

Fixtures, scenario globs, ports and the fault suites:
[Testing strategy](../../docs/src/content/docs/contribute/testing.mdx).
