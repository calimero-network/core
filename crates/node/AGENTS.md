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
  "An app group's tables"): actions, the xcall outbox, dead letters and compute runs
  are `calimero-collections` tables (`AppTables`, a `rows::Store` over the group's hidden
  rows under `rows::TABLES`, `Store::hidden`), so the disk shows no id and no order. The store
  holds the group's table keys in memory to read a range in order. An entry's writes stay pending until
  the batch commits, as the system state's: `AppMachine::apply` hands them to the batch
  (`AppTables::flush`, a read fault fails the entry), `committed` lets them go, `restore` opens
  the tables again, and a fork (`AppMachine::fork`) shares the key set by copy. Each table
  writes its layout's version row with its first write; a group whose table holds another
  version than `tables::VERSIONS` names is refused as it opens, naming the table. Idempotency
  records, blob records and the app's own keys stay hidden rows of their own tags.
  Regression: `component/tests/runs.rs`'s `a_table_at_another_version_is_refused_as_the_group_opens`.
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
- **The founder founds, once.** The node row `cluster_key::Founding`, written before the system
  group is formed, says where its K_c came from: it writes the genesis (`New`), or first puts in
  place the state of its backups (`Restoring`) or of the operator's recovery (`Recovering`), whatever
  options a later start has; a node without it founds nothing. A node that knows no genesis ends
  its reconcile pass in `Node::found`, before anything is written.
- **Peer channels are attested.** Nodes talk over sealed channels (`internal/*`) whose key is
  attested like any client's, plus the cluster secret (an HMAC of K_c).
- **Peer identity.** A channel names its node (`x-calimero-node`); `Node::identify_peer` attests
  that node's registered address itself and takes the claim only if the quote names the key.
  The Raft routes also take a node the system group's committed membership still names
  (`identify_raft_sender`), for that group's messages only: a leader voting itself out.
  From the leader that has left it, they take only the lead it hands on (`still_sends`).
  A node that follows it no more answers an append by a lesser vote than its own with its own,
  and refuses the rest (`admit_raft`).
- **The inbound gate.** `api::internal::request_peer` identifies who asks on a peer route, and an
  app's data goes only to a node of the cluster whose attested release is approved for the app
  (`caller_may_hold`); a Raft message also needs its sender to be a
  member of the group. Outbound bytes go only to peers `Node::may_send` allows.
- **Raft addressee.** Every Raft message names its `target`; any other node refuses it
  `421 NOT_ADDRESSEE`, so a message that reaches a reused address moves no term or log.
- **Strong views share their rounds.** Strong views of one app that arrive together share one
  read-index round (`Node::app_read_round`, `ReadRounds::round`), never one begun before they arrived.
- **Access is judged fresh.** A credentialed or gated request reads the system state at a read
  index (`Node::sys_fresh`), so a removal committed on another node holds at once.
- **Idle groups go quiet.** `Node::reconcile` calls `Engine::set_quiet`: an idle group whose followers caught up stops
  heartbeating until it is written to (calimero-log's `quiet`); `internal/raft` takes a node's
  `Alive` notice on its sender alone, and `internal/raft/batch` carries `Quiet` and `Wake`
  notices judged as a heartbeat of their group. `calimero_raft_quiet_groups` counts them.
- **An organization lives where it is used.** A tenant group is held by its voters and the replicas of its
  organization's apps only (`Node::meant_to_hold`): its leader adds those as learners and
  removes the rest (`tend_tenant_learners`), and any other node drops its copy after
  `TENANT_DROP_GRACE`, unless the group counts its vote by then
  (`Engine::remove_group_unless_voter`).
- **An organization without a copy is asked of its leader.** A node that holds no copy of an organization reads a governance
  standing from its tenant group's leader (`internal/org-read`, `node/org_read.rs`), found
  through root's `group_voters`; the answer is `Org::as_seen_by` the accounts asked about.
  Every other route naming such an organization or one of its apps is relayed whole to a node
  that holds it (`api/relay.rs`), which judges it; a relayed request is never relayed on.
  A route naming its organization in the body relays from its handler (`relay::for_subject`:
  `POST /apps`, consent requests), and an invite sign-up asks the leader for the invite.
  Every route naming one where the route layer does not see it (body, query, another path
  parameter) is in `relay::NOT_SEEN_BY_THE_LAYER`, relayed or answered here with why; the
  openapi test `every_route_naming_an_organization_or_an_app_relays_or_answers_here` fails on
  one left out. The operator's routes relay too: the node reached judges the ops token and
  vouches for it to the holder (`relay::OPERATOR_HEADER`, taken only from an identified
  peer); an `/ops/` route that acts on the node reached is in `relay::OPS_ANSWERED_HERE`.
  `Node::org_fresh` on such a node fails at once and counts (`Node::fresh_without_copy`), so
  a route that should relay never judges on root's mirror. A system write about such an
  organization is written by a holder (`internal/system/write`, `Node::sys_write_on_holder`),
  and one at a node whose copy hears of no leader by the leader the other voters name
  (`Node::sys_write_at_leader`), sent once.
  The cluster tests run again sparse
  (`CALIMERO_TEST_SPARSE`, `tests/harness/cluster.rs`): three more nodes hold every organization,
  the tests' clients reach only nodes without a copy, and each cluster asserts no node counted
  one; a test about which nodes hold what starts with `Cluster::start_dense*`
  ([testing](../../docs/src/content/docs/contribute/testing.mdx#nodes-without-a-copy-sparse-clusters)).
- **One request per leader.** A follower asks a leader about every group it leads in one
  `internal/read-index` (`Node::leader_index`, `node/read_index.rs`), and a leader shares one
  confirmation among the peers asking (`led_read_index`); each index is still from a round begun
  after the request arrived. A peer that answers `404` is asked group by group.
- **Entry format** (`component::ENTRY_FORMAT`, 2). An app entry is its format as one byte (a
  CBOR integer below 24), then the command as CBOR (`component::encode_entry`,
  `decode_entry`), adjacently tagged (`{ "op": <name>, "args": <its fields> }`, the name first,
  so it decodes in one pass; system entries alike). Format 1 carried the removed pipeline
  engine's commands and is not read, nor are the release candidates' entries (JSON, `{` first,
  and marker 3): a mixed cluster stops at the first entry of the other format. An entry this
  release cannot decode, or of another format, stops the group on that replica
  (`StateTx::fail`), never a partial or skipped apply. A release that raises the format writes
  it only once every replica of the group reads it, or declares a cutover.
- **Everything stored is CBOR** (`calimero_control_plane::stored`, re-exported as `stored`, through `calimero-cbor`): `stored::row` for a row
  a replica writes on its own (an app's head and events, idempotency, blob and
  run records, the system state's rows), deterministic so replicas hold the same
  bytes; `stored::entry` for a log entry (app and system: `system::encode_cmd`,
  `decode_cmd`), its maps in their own order. The HTTP API, peer RPCs and apply's answers stay
  JSON. A decode error is logged by kind (`log_safe::cbor`), never its words.
- **Stored formats** are `calimero-log`'s (`STORE_FORMAT`, `SNAPSHOT_FORMAT`); a change raises
  the version and keeps a reader for the old one.
- **Feature gates** (the control plane's `system/cluster_version.rs`). An entry shape an older release cannot apply
  alike is a `Feature` with the release it ships in; `Node::sys_write` refuses it
  `409 FEATURE_NOT_ACTIVE` below the logged cluster version, which the system leader raises once
  every node supports it. 1.0.0 is a hard cutover from its release candidates: genesis logs
  1.0.0, every rule a release candidate gated is on from the first entry, and the list starts
  again with `ClusterVersion` alone.
- **Apply reads only the log.** Apply judges an entry by the cluster version logged before it
  (`SystemState::cluster_brings`) and by the entry's own time, never a node's clock, so a log
  replays the same on every replica.
- **Runs leave the async workers.** A WASM run inside a group's proposal lock goes through
  `node::off_workers` (`block_in_place`), so Raft heartbeats and HTTP keep their workers.
  `Node::run_logged` first attempts it on the worker under `AttemptLimits`; an attempt that
  traps is discarded and the run made in full off the workers, and an app's method that was cut
  or ran long lately skips the attempt (`Engines::may_attempt`). A host call that waits or has an outside effect must call
  `HostCore::begin_heavy_call` first. Regressions: `tests/it/component_cluster/attempts.rs`.
- **Logged runs hold no read lock.** `Group::propose_led_staged` reads the applied state, drops
  the lock, then runs the guest; an entry that commits meanwhile makes the run a `conflict`.
- **Calls overlap their commits.** A call builds through `Group::propose_pipelined` on a fork of the app's machine (`AppMachine::fork`)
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
  routing, peers, forwarding), `node/read_leases.rs` (the groups' read leases and the clock checks
  that allow them), `node/removal.rs` (taking a removed node out of the system group), `local.rs` (`merod local`), `inspect.rs` (`merod inspect`),
  `testing.rs` (test hooks, feature `testing`).
- **System group**: its state and rules are the
  [`calimero-control-plane`](../control-plane/AGENTS.md) crate (`crates/control-plane/src/`:
  `system.rs` (state, shared rules and queries, dispatch), `system/<area>.rs` (one per `Area`:
  `fleet`, `packages`, `apps`, `compute`, `accounts`, `sessions`, `recovery`, `approvals`,
  `deployments`, `sign_up`, `orgs`, `updates`; each holds its commands and the queries only it
  calls, and each but `updates` also owns its tables (`SystemState::fleet`,
  `SystemState::packages`, `SystemState::orgs` and so on); each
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
  `SESSION_SHARDS` session groups, each on three voters placed across the fleet
  (`placement::family_voters`, `Node::tend_placed_voters`), every other system member a
  learner; a node is drained (`DrainNode`) before it is removed, or before its apps move where fewer than 3 stay; `system/tenant_sync.rs` (control plane) keeps
  a tenant's replica of root's records and root's mirror of each tenant
  ([design note](../../docs/design/system-group-sharding.md)).
- **App groups**: `app.rs` (`AppMachine`), `component.rs` (entries and apply),
  `component/` (`action`, `blobs`, `runs`, `proofs`, `tables`,
  `xcall`), `idempotency.rs`, `node/leads.rs` (handing leads on), `node/org_moves.rs` (the end of a move to another organization).
- **Running components**: `node/component.rs` (calls, views, actions, xcalls), `node/engines.rs`
  (`Engines`: the app and compute wasmtime engines and the components prepared on them),
  `action_streams.rs` (an action's live answer, in memory),
  `node/component/{files,uploads,compute}.rs`, `node/component/compute/` (driving compute
  runs), `compile.rs`.
  A view that answers `bytes.answer-stream` is served by `api/view_stream.rs` (a record, the segments, a trailer;
  at most `maxViewStreamsPerNode` (a cluster quota, read at each admission) at once, a share each for an account, an app and callers without an account (per app and on the whole node), sent in 256 KiB chunks, a stalled or too slow reader dropped); `Node::view` refuses such an answer, `Node::view_streamed` passes it on.
  `api/app_export.rs` serves `POST /apps/{app}/export` (the app's state and files as one stream whose record carries a manifest, from one snapshot; one at a time per app; the owner or an organization admin with a passkey step-up, never an API key) and `/export/{ref}` (the owner and members), running no app code and ignoring the egress switch, and logs each export through these two routes in the export log (`GET /apps/{app}/export/log`), apart from the egress log; a stream asks again every `EXPORT_RECHECK`, and at each new file, whether its caller still may export.
  `api/public_views.rs` serves a view marked `public_view` to anyone at `GET /apps/{app}/public/{method}`, in the clear (a middleware outside the sealed channel and CORS) and over the sealed route: the anonymous caller runs it through `ViewRequest::public_view` once the release declares `bytes.egress` and the owner has it on, a stream goes out as its bytes alone (`view_stream::serve` with `raw`) and is logged as `public`.
- **HTTP API**: `api.rs` (router, `principal`, `gate`, shared helpers), `api/<area>.rs` (one per
  area, each with its `routes()`), `api/openapi.rs` (`docs/public/openapi.json`),
  `api/limits.rs` (`ApiLimits`: the node-local export, sign-up, visitor and unknown-API-key
  limiters), `connections.rs` (the connections taken within the open-files limit: the clients' share and
  the reserve for peers and the operator),
  `error.rs`, `metrics.rs`, `consent_page.rs` and `consent_page/`, `app_host.rs` (frontends; a page its release marks is served on its instance's route, framed by the websites `api/embed_sites.rs` names, while its organization's `allowEmbedding` holds),
  `origins.rs` (new registrations; the rest is the control plane's), `presence.rs` (members' presence, and a public link's visitors' where the release declares `visitors.presence`: `api::presence_gate`, `public_links::visitor_presence_gate`, `presence::Viewer`, `MAX_VISITOR_AUTHORS_PER_APP`, `EventStreams::take_visitor`; refused below `Feature::VisitorPresence`); a visitor's `/events` stream where the release declares `visitors.events` (`api::EVENTS_GATE`, `public_links::visitor_events_gate`, `SystemState::visitor_hears`, the leader's `HostCore::with_visitor_audience` and `EventOut::visitor`; refused below `Feature::VisitorEvents`); a visitor's byte body where the release declares `visitors.bodies`, the method `visitorBody` and the link `maxBodyBytes` (`public_links::visitor_body_gate`, stored under `component::link_uploader`, `CallBody::visitor`, the leader's `visitor_body_refusal`; refused below `Feature::VisitorBodies`), `watch.rs` with `api/watches.rs` (live views: watch streams
  on `/apps/{app}/events?watch=true`, each watch's read set checked against every applied
  diff through `AppMachine::changes_tx`, and a view that read the directory
  re-run only on an applied system entry that may change a fact it read (the control plane's `system/effects.rs` classifies each command; an unclassified one touches every such view), a clock reader on every app entry and a blob reader on a blob change; watches of the same view, arguments and caller share one run per state, at most `MAX_CONCURRENT_RERUNS` at once and `MAX_RERUNS_PER_SEC` a second, past which a watch waits a longer interval; the holder is judged on each system entry that is not a token refresh and
  before each frame; the new answer is pushed as `view-result` (first change at once, then
  at most once per the watch's interval (the view's `watchIntervalMs`, default 1 s; a
  client's `intervalMs` can only lengthen it, `watch::interval_of`), skipped when its hash
  is unchanged, a bare
  `view-changed` over `MAX_PUSHED_ANSWER_BYTES`)).
- **Packages and releases**: `packages.rs`, `runtime.rs`,
  `node/runtime.rs`, `report.rs`, `egress.rs`.
- **Upgrades**: `node/cluster_version.rs`, `node/auto_updates.rs` (`AutoUpdates`: the passes'
  due time, turn and memory), `node/restore_points.rs`,
  `api/upgrades.rs`, `api/update_policies.rs`, `api/undo.rs`.
- **Peers**: `node/peers.rs`: `Peers` owns the channels to peers and their attested releases,
  the callers identified, the session issuers attested and the attestations under way; the
  `Node` methods beside it reach peers (`peer_post`, `peer_raw`, `peer_stream`), identify callers
  (`identify_peer`, `identify_raft_sender`) and attest session issuers (`session_issuer`, `warm_issuers`).
- **Keys and attestation**: `kms.rs` (K_r), `cluster_key.rs` (K_c), `signing_key.rs` (receipt
  key), `attest.rs` (quotes), `rollback.rs`, `peer_tls.rs`.
- **Storage, blobs and files**: `files.rs` and `files/wrap.rs`, `node/blob_guards.rs`,
  `node/segments.rs`, `node/disk.rs`, `backup.rs` (keys, writing) and `backup/` (`checked` what a pass found, `found` which backup is taken, `manifest`, `segments` files' bytes, `uploads`, `pack`, `copy`, `chain` and `build` for a minute's state), `last_written.rs`, `node/backup_pass.rs` (one pass over the groups this node backs up), `node/backup_files.rs`, `node/builds.rs` (the state of a minute, `api/builds.rs`), `node/restore.rs`, `node/present_secrets.rs`, `node/left_groups.rs`, `recovery_disk.rs` and
  `node/recovery_disk.rs`, `node/digests.rs`, `node/difference.rs` (a
  difference between an app's replicas, until root's log has it, and what is known of one),
  `node/pieces.rs` (the packs of apps' log entries and
  their full copies), `node/proof.rs` (which state a majority of the voters
  proves, and where a group's log ends).
- **Job nodes**: `job_node.rs` and `job_node/`, `job_wire.rs`, `node/job.rs` (`JobNodes`: the
  remembered attestations, the replicas-current flag and the transfer and control places).
- **Accounting and logs**: `usage.rs`, `log_safe.rs`.

## Where to look

| Subject | Design | Code |
| --- | --- | --- |
| Write path, leader races, async workers | [write-path](../../docs/src/content/docs/protocol/write-path.mdx) | `node.rs`, `node/disk.rs` |
| Fresh reads, strong views | [reads](../../docs/src/content/docs/protocol/reads.mdx) | `node.rs`, `node/read_leases.rs` |
| Placement, membership, replica moves | [replication](../../docs/src/content/docs/protocol/replication.mdx) | `placement.rs`, `membership.rs`, `node/removal.rs` |
| Peer channels, the gate, Raft addressee | [networking](../../docs/src/content/docs/protocol/networking.mdx) | `api/internal.rs`, `system/routing.rs` |
| System commands and proofs | [system group](../../docs/src/content/docs/protocol/system-group.mdx) | `crates/control-plane/src/system.rs`, `proof.rs` |
| Sessions, ceremonies, refresh | [sessions and authority](../../docs/src/content/docs/protocol/sessions-and-authority.mdx) | `api.rs`, `api/auth.rs` |
| Passkeys, recovery, origins | [identities](../../docs/src/content/docs/protocol/identities.mdx) | `api/passkeys.rs`, `origins.rs` |
| Governance, approvals, deployers | [governance](../../docs/src/content/docs/protocol/governance.mdx) | control plane's `system/approvals.rs`, `system/deployments.rs` |
| Orgs, teams, grants, guests, links | [organizations](../../docs/src/content/docs/protocol/organizations.mdx) | control plane's `system/orgs.rs`, `api/public_links.rs` |
| Packages, instances, deployments, units | [packages](../../docs/src/content/docs/protocol/packages.mdx) | `packages.rs`, `api/apps.rs` |
| Upgrades, cluster version, policies, undo | [upgrades](../../docs/src/content/docs/protocol/upgrades.mdx) | control plane's `system/updates.rs`, `node/auto_updates.rs` |
| The consent page | [consent page](../../docs/src/content/docs/protocol/consent-page.mdx) | `consent_page.rs` |
| Component runs, actions, outbound | [execution](../../docs/src/content/docs/protocol/execution.mdx) | `node/component.rs`, `component/action.rs`, `action_streams.rs` |
| Secrets, the cluster operator's secrets and their grants | [secrets](../../docs/src/content/docs/protocol/secrets.mdx) | `system/deployments.rs`, `api/ops.rs`, `Node::outbound_for` |
| Xcalls and delegation | [xcall](../../docs/src/content/docs/protocol/xcall.mdx) | `component/xcall.rs` |
| Blobs and files | [blobs](../../docs/src/content/docs/protocol/blobs.mdx) | `component/blobs.rs`, `node/component/files.rs` |
| Compute, job nodes | [compute actions](../../docs/src/content/docs/protocol/compute-actions.mdx) | `component/runs.rs`, `job_node.rs` |
| Quotes, receipts, peer trust | [TEE attestation](../../docs/src/content/docs/protocol/tee-attestation.mdx) | `attest.rs`, `signing_key.rs` |
| K_r and K_c | [encryption](../../docs/src/content/docs/protocol/encryption.mdx) | `kms.rs`, `cluster_key.rs` |
| State on disk, backups, recovery | [storage](../../docs/src/content/docs/protocol/storage.mdx) | `backup.rs`, `node/backup_pass.rs`, `recovery_disk.rs` |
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
3. **Keep old entries replaying.** An entry an earlier 1.x release logged applies as it did; a
   new rule is a `Feature` the logged cluster version brings, never a silent change of `apply`.
4. **Raise a format, keep its reader.** `ENTRY_FORMAT`, `STORE_FORMAT` and `SNAPSHOT_FORMAT` move
   with a reader for the old shape and a test that reads it, or a declared hard cutover.
5. **Judge authority twice.** The API refuses before it asks for a passkey or a signature, and
   `Node::sys_write` refuses what `system::prejudge` finds `apply` would refuse before it proposes
   it; `apply` judges the same rule again on every node.
6. **Identity from proofs.** A caller is who its credential or signature says, never a field.
7. **Bound every input.** Each input from outside has a named limit constant, checked before the
   costly work.
8. **Nothing slow on the async workers.** WASM runs go through `off_workers` (past a logged
   run's capped attempt), store writes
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
13. **Every wait in a loop or a pass names its bound.** Each `.await` in a background loop, a
    reconcile/tend/sweep step or a per-item pass has a deadline (a `calimero_log::Deadline`, a
    `timeout`, or a `select!` on the stop token), and one item that fails or times out is logged
    and the pass goes on to the next. A group write past its deadline answers
    `WriteError::TimedOut`: its entry may still commit, so it is retried idempotently, never
    taken as failed.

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
