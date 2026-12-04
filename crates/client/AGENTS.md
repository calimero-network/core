# calimero-client

Rust client for Calimero nodes: verifies the node's attestation
(`attest.rs`, shared with the node), seals every request (`calimero-sealed`),
signs in with a `Passkey` (feature `testing`: `SoftAuthenticator`) or an API key,
and calls every route of the node through a route layer generated from its OpenAPI
document (`client.orgs().get(..)`, `client.apps().call(..)`; below).

The attestation check (`attest::verify`) is the one place clients and peers decide
trust: quote genuine (or an allowed mock), report data =
`nonce || SHA-256("calimero.tee-attest.transport-key.v1" | app_hash | transport_key)`.
A real quote also needs a measurement policy (`Measurements`): `None` (the default)
refuses every real quote, `Pinned` checks fixed allowlists, `Release` fetches the
Sigstore-verified `published-mrtds.json` of the release the node names and requires a
matching allowed profile; then `policy_valid` (TCB status, debug TD, app-hash binding).
mero-js `src/runtime/attestation.ts` implements the same check; change both or neither.
Node-only helpers beside it (no client or mero-js counterpart): `configured_min_release`
refuses a node's `--peer-min-release` below `DEFAULT_MIN_RELEASE`, and `check_own_profile` /
`verify_own_profile` check that a TD's own registers match its declared profile in its signed
release (`calimero_node::attest::check_own_profile`, at start on TDX).
The quote step itself (`verify_quote`, then `judge` for a real quote's registers) is
shared by `verify`, `verify_receipt_key` and `attest::release::verify_release`.
A document that carries `kms` (`KmsKeys`: what the node verified of the KMS its storage
and disk keys came from, asked with `purpose=kms`) passes `verify` only if its report
data is `kms_report_data`: `nonce || SHA-256("calimero.tee-attest.kms-evidence.v1" |
transport_binding | SHA-256(JCS(kms)))`. Opt in: a document without `kms` is checked
exactly as before. mero-js does not ask for it yet; the attestation verifier
(mero-tee) recomputes it, pinned by `the_kms_binding_matches_the_published_vector`.

`HttpAttestor` (every client channel) asks `GET /attestation` for the interval form
(`form=interval`, `INTERVAL_FORM`): the node answers from a quote it makes once a minute over an
Ed25519 interval key held in memory, `report_data = quoteNonce || SHA-256("calimero.tee-attest.interval-key.v1"
| transport_key | interval_key | u64_be(issuedAt))` (`interval_report_data`), with `interval`
(`IntervalProof`): that key's signature over `"calimero.tee-attest.interval-sig.v1\0" | nonce |
app_hash | transport_key` (`interval_message`). `verify` takes a document with `interval` only through
`verify_interval`: `issuedAt` at most `INTERVAL_QUOTE_MAX_AGE_SECS` old and
`INTERVAL_QUOTE_MAX_SKEW_SECS` ahead by this clock, the strict signature over this nonce, then the
same quote check (`verify_quote`) over `quoteNonce` and the interval binding. A document without
`interval` (a node before the form, or one with no current interval quote) is checked as before.
mero-js, mero-kotlin and mero-swift ask for and check the form the same way.
A policy with `require_fresh_quote` (the node's peer policy) neither asks for the form nor takes it:
`verify` refuses a document with `interval`, so a peer channel rests on a quote over its own nonce
(`a_fresh_quote_policy_refuses_an_interval_answer`).

The receipt-key binding hashes `Governance::canonical`, the governance JSON in
declaration order; `deployments` and `deployers` are written only when not the
defaults (`open`, `operator`), so a default cluster binds the bytes it did before
(`the_default_governance_binds_the_bytes_it_did_before_deployers`). A client that
recomputes it must keep them when the attested object has them; mero-js does
not compute this binding yet. The binding (`receipt-key.v3`) also takes the
cluster name (u32-BE length-prefixed) and the node id (u64 BE), and
`verify_receipt_key` checks them against the cluster and node the caller
expects, not the document's own fields: `verify_app_cluster` takes the cluster
from the entry node's sealed answer (`GET /apps/{app}/attestation` names it)
and each replica's id from the same answer
(`a_receipt_key_quote_is_bound_to_its_node_and_cluster`). Nodes before
`RECEIPT_KEY_BOUND_SINCE` (1.0.0-rc.19) quote the unbound `receipt-key.v2`
form; `verify_unbound_receipt_key` checks it for `calimero-node` alone, while
its cluster still runs such a node, and a client never takes it
(`an_unbound_receipt_key_quote_is_not_a_bound_one`).

Hybrid keys ([design](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65)):
asked with `hybrid=true` (`HYBRID_QUERY`), a node names `receiptKeyHybrid` and
its quote binds `receipt-key.v4` (`hybrid_receipt_key_binding`: the whole
1984-byte hybrid key in place of the Ed25519 one); `verify_receipt_keys` takes
either form and answers `ReceiptKeys { ed25519, hybrid, governance }`, the
Ed25519 half of a hybrid key required to be the receipt key.
`verify_app_cluster` asks every replica so and keeps `AttestedCluster::hybrid`;
`pipeline_receipt` sends `x-calimero-signatures: ed25519+ml-dsa-65`
(`SIGNATURES_HEADER`), and `verify_pipeline_receipt` requires the
`hybridSignature` from a replica that named a hybrid key. `Receipt` and
`AccountProof` carry an optional `hybrid_signature` (`verify_hybrid`).
`verify_orchestrator_keys` does the same for `orchestrator.v2`
(`hybrid_orchestrator_binding`, `clusterIdentityHybrid`).

`verify_job_key` (`purpose=jobs`, a job node's attestation, `AttestationDoc::job_key`,
absent from every other document) shares `verify_report`: report data =
`nonce || SHA-256("calimero.tee-attest.job-key.v1" || x25519 transport key || ed25519 job key || release || cluster || node id)`
(text length-prefixed), so swapping any of them breaks it. It answers `(transport_key, job_key)`; the leader checks a job node with it, and
`Client::verify_receipt` each job key a pipeline receipt names (mero-js `jobKeyBinding` mirrors the binding).

`verify_orchestrator` (`purpose=orchestrator`, any replica of a cluster; `AttestationDoc::cluster_identity`) shares `verify_report`: report data =
`nonce || SHA-256("calimero.tee-attest.orchestrator.v1" || x25519 transport key || ed25519 cluster identity)`
(`orchestrator_report_data`, one function for node and client), so a quote of another purpose never verifies as it.
The caller passes the identity it expects (`GET /ops/cluster`) and gets the transport key back; a job node answers `404`.
mero-js has no counterpart yet; the vector is `the_orchestrator_binding_matches_the_published_vector`.

Release attestations (`attest/release.rs`, made by `merod attest`): a quote a node makes
before it holds any key, report data
`nonce || SHA-256("calimero.tee-attest.release.v1" || u32-BE-length-prefixed merodVersion,
merodSha256, teeRelease, teeProfile, identity)`. `verify_release` refuses another format,
nonce or claim, then runs the same quote check (a `Release` policy reads the release the
claim names) and refuses an envelope whose registers or profile are not the verified
quote's. `fetch_release_attestation` gets one from `GET /attestation/release`. Only
managers use it (mdma, `meroctl attest release`); mero-js has no counterpart.

Errors: `Error::Api` is the node's answer (`{ error, message, details }`);
`Error::Transport` is not reaching, attesting or understanding it. One envelope
refusal is an answer too: a sealed request past `MAX_SEALED_BYTES` comes back
`413` in the clear, and `sealed_error` makes it `Error::Api { 413, TOO_LARGE }`.
`421 WRONG_NODE` (the node runs a release the account's owners have not
approved: it neither issues nor takes their sessions) is `Error::WrongNode`: send
the request to another node.

Sessions refresh on their own: a `401` to a request sent with a session token this
client holds the refresh token of is refreshed once (`Client::refresh`, which any
node takes) and the request sent once more (`Transport::send`: `send_once`, then
`refreshed_after`; the `Request` keeps its `Body` for that). Requests that get a `401` together refresh once
(`refreshing`): a refresh token presented twice ends the session. A `401` to
`auth/refresh` itself, an API key, or a session held without its refresh token is
returned as it is, and so is one to a request whose JSON body carries a passkey's
approval (`confirm`): the node spent its single-use challenge on the first send, so
sent again it could only be `400 UNKNOWN_CHALLENGE` (test
`a_401_to_an_approved_request_is_not_refreshed_or_sent_again`). The node answers a
refused approval `403` (`SIGN_COUNT_REPLAYED`, `ASSERTION_REFUSED`); this keeps
the `401`s left (`PASSKEY_UNKNOWN_HERE`, and an older node's refusals) from being lost. Why a `401` can need it: the node that issued the session was
removed, or replaced on a new data directory (a new signing key); a node's
restart keeps its key, and a stopped node's sessions verify on the others
(node `AGENTS.md`, "Sessions are node-signed"). Test:
`a_removed_nodes_sessions_are_refused` (node `tests/it/cluster/sessions.rs`).

A sealed handshake the node refuses `busy` (its rate of new sessions,
merod's `--sealed-handshakes-per-second`) is tried again up to five times, after
the longer of the `Retry-After` it names and a backoff doubling from 1 s to 4 s, plus up
to half again at random (`calimero_sealed::client::handshake_pause`; tests
`a_rush_of_clients_past_the_handshake_rate_all_open_their_sessions`,
`a_refused_handshake_waits_its_backoff_with_jitter_whatever_retry_after_says`).
Every retry of a `503` waits a jittered pause (half to all of its backoff), so
clients a busy node refused together do not come back together.

Calls are retried with the same key: `client.apps().call` (and
`apps().method`, the routes the document marks `x-calimero-retry-requires:
idempotencyKey`) always sends an idempotency key (the caller's, else a new
`node:c-…` key, which the node keeps in its short-lived class, 10 minutes) and
sends the call again with that key while the node answers `503` or cannot be
reached (`Error::is_unavailable`; 200 ms doubling to 2 s, 6 retries); `apps().view`
is retried too. A call that did commit is answered from its record. A call sent
with a passkey (a `confirm` method) is not retried: its challenge is single-use. Tests: `retry_tests`, and `calls_without_a_key_each_run_once` in
`crates/node/tests/it/cluster/calls.rs`.

`Client::follow_leaders(true)` (`Transport::follow_leaders`, off by default) may send an app's calls
(`POST apps/{app}/intents` by the body's `method`, `apps/{app}/methods/{method}`; never views) to
the node a replica named in `x-calimero-leader` (`LEADER_HEADER`) for that method, when that answers
faster than through the node connected to
([Clients are sent to the leader](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-the-leader)).
`Route` keeps, per app, a moving average of a call's latency both ways: it tries the leader until it
has one (leaving out the call that opened its channel), then takes the faster way, and every
`PROBE_EVERY`th call the other. The leader's channel is a `Transport` of its own, attested under the
same policy, sharing the credential (`Held`: the session, its refresh, `forget`); at most
`MAX_LEADER_HINTS` apps and channels and `MAX_FOLLOWED_METHODS` methods per app are kept, past which
they are forgotten. A leader that cannot be reached or answers `421` is forgotten, and the call goes
to the node connected to when sending it twice is safe (`Request::resendable`: a call with its
idempotency key, never one carrying `confirm`). mero-js's `followLeaders` (`LeaderRoute`) does the
same. Tests: `transport::tests` (`a_route_*`, `only_calls_follow_the_leader`),
`a_client_following_leaders_sends_calls_to_the_leader_and_keeps_views`
(`crates/node/tests/it/leader_hints.rs`).

Files are uploaded by `Client::upload_file(app, reader, size)` (`files.rs`, `meroctl file upload`):
a file of at most one part (`FILE_PART_BYTES`, 16 MiB) is one `POST /apps/{app}/files`; a larger one
begins a session (`POST .../files/uploads`) and sends each part with `PUT .../parts/{k}`, reading one
part at a time from a seekable reader. A part that gets a `503` or a dropped connection is sent
again, then the node's `next` (`GET .../uploads/{u}`) is asked for; `409 PART_OUT_OF_ORDER` moves to
the `next` in its `details`; `404 UPLOAD_UNKNOWN` begins the session again once; `complete` is
retried on `503` with backoff; any other refusal (`413`, `429`) aborts the session and is returned.
Tests: `files::tests`, against a mock node over the real sealed channel, with a proxy that cuts
the connection.

`Client::export_file_to(app, id, out)` (`files.rs`; `export_run` serves `meroctl cloud compute pipeline download`) streams a file's bytes to an `AsyncWrite` and returns `ExportedFile { size, sha256 }`.
It asks `POST .../files/{id}/export` (no body) for the file's record, `{ app, id, size, sha256, segments }`, and fetches each segment, the file's bytes, from `GET .../segments/{k}` one at a time over the sealed channel, so memory stays bounded by one segment.
It checks the segment list against the file id, each segment against its hash before writing any of it, and the size and SHA-256 at the end.
Until it returns `Ok`, `out` holds authentic bytes that may be a prefix of the file, so a caller writing to disk writes a temporary file and moves it into place after success (as `meroctl` does with `<target>.part`).
`Client::export_file(app, id)` is the same call into a `Vec<u8>`.
`Client::export_app(app, dir, passkey)` (an empty `dir`, else `DirNotEmpty`; the passkey answers the node's step-up) and `Client::export_ref(app, ref, out)` (`app_export.rs`, `meroctl app export`) take the app's data out through `POST /apps/{app}/export` and `/export/{ref}`, which stream as a view does.
`export_ref` checks the pieces' segment list against the ref and returns `ExportedFile`.
`export_app` checks the stream's manifest against its pieces (each id is the hash of its segment list), cuts the bytes into `state.rows` and `refs/<id>` checking each file's SHA-256, and writes `manifest.json` last, so a directory with one has every file its manifest lists; its `complete` says whether the manifest also lists nothing left out (`missing`, `plain_blobs`).
`Client::export_run(app, run)` takes every output of an ended pipeline run under one export (`POST .../pipeline-runs/{run}/export`) and answers a `RunExport`, whose `file_to(id, out)` writes one of them with the same checks; `meroctl cloud compute pipeline download` and `receipt --verify` use it.
It refuses an id the answer does not name, and against a node of a release without the route (a `404` that is not the node's `NOT_FOUND`) it exports each file on its own.

`client.apps().run_logs(app, run)` lists the module log of each attempt of a compute run that kept one (`{ logs: [{ attempt, id, size, sha256 }] }`, the app's file handlers only); `export_file` reads one, and `meroctl cloud compute logs` and `meroctl cloud compute pipeline logs` print it.

`receipt.rs` holds the signed pipeline run receipt (`PipelineReceipt`, `StepRunProof`) and the one message the node signs and `verify_pipeline_receipt` rebuilds: `"calimero.pipeline.receipt.v1\0" || JCS(receipt)`, checked over the JSON as sent. `Client::pipeline_receipt` fetches it with `?version=2` and `Client::verify_receipt(app, run, answer)` checks it under the answering node's key from `verify_app_cluster` and that it names that app and run (a replica may sign any run's receipt); `meroctl cloud compute pipeline receipt --verify` also compares each downloaded output with the receipt.
`verify_pipeline_receipt` answers the receipt parsed from the canonical bytes it verified: JCS writes every number as an f64, so a number past 2^53 has two spellings that verify, and only the canonical one was signed.
Version 2 also proves each job's report: `verify_job_reports` requires each step's runs listed once in index order (a cached one with `cached: true`), binds every proof to `<run>.<step>.<index>`, rebuilds the message the job signed (`report_message`, the one encoder; the node's `job_wire::report_message` calls it) from the proof and its `job` evidence (result hash, message, each output's segment hashes, the log), checks its SHA-256 against `reportSha256` and the job key's Ed25519 signature over it (strict), and refuses a leader-ended proof (`failed:` one of `LEADER_FAIL_REASONS`, or `cancelled` without a report) that names a report, outputs or usage; an outcome in neither list is refused.
Each job key is then held to `jobAttestations[key]`: the job node's `purpose=jobs` quote the leader admitted it on, checked with `verify_job_key` under this client's policy and required to name that key, the proof's node, the cluster `verify_app_cluster` attested and the receipt's cluster identity. Without the attestation a job signature proves only what the replica already signed.
What a job signed is proven this way; the rest (the run's and steps' states, cached runs, and the node and key a leader-ended run names) is the signing replica's word, and a job quote is judged under today's policy, so a platform whose TCB has since fallen out of date fails it.
A receipt of version 1 (the default answer, and every answer of a node before this) or a proof written before job evidence existed is refused, never passed. mero-js `src/client/receipts.ts` implements the same checks; change both or neither.
Core owns the vectors mero-js tests that against: `tests/receipt_vectors.rs` builds `tests/fixtures/receipt-vectors.json` from these functions and fails while the file differs; `UPDATE_RECEIPT_VECTORS=1 cargo test -p calimero-client --test receipt_vectors` rewrites it.
CI's `clients` job copies it over mero-js's and fails on any difference, so refresh mero-js's copy in the paired PR.

`recovery.rs` is the recovery disk's holder side: making a backup key pair (`new_keypair(KeyKind)`, X-Wing by
default), checking a file's header (`verify_header`, `verify_attestation`) and opening its data key (`open_key`).
A file sealed to an X25519 key is format 1 (the `hpke` crate, DHKEM(X25519)); one sealed to an X-Wing key
(`x-wing`, X25519 + ML-KEM-768) is format 2, or format 3 once the cluster signs hybrid (sealed as format 2,
signed by the receipt key's `ed25519+ml-dsa-65` form named in `signingKeyHybrid`), HPKE base mode under `kem_id` 0x647a through
`recovery/hpke_base.rs`, the RFC 9180 key schedule written out and tested on RFC 9180's DHKEM(X25519) vectors
([Recovery files](https://calimero-network.github.io/core/protocol/storage/#recovery-files)). mero-js
`src/recovery/backup-files.ts` and calimero-client-py `calimero_client_py/recovery.py` read all three; change all
three or none. `recovery/tests.rs` builds `tests/fixtures/recovery-v2.json` (a format-2 header from fixed
inputs, the interop vector) and `recovery-v3.json` (that header in format 3; ML-DSA signs hedged, so only an
update rewrites its signature) and checks them, `recovery-v1.json` (a format-1 file, which must keep opening) and
`x-wing-draft-06.json` (the X-Wing draft's vectors) against the SDKs' copies;
`UPDATE_RECOVERY_VECTORS=1 cargo test -p calimero-client --lib recovery::tests` rewrites the vectors and every copy.

`pipeline_events.rs` holds the typed, metadata-only events of `GET /apps/{app}/pipeline-runs/{run}/events` (`RunEvent`, `StepEvent`, `Snapshot`, `PipelineEvent`) and `RunProgress`, which reads the run view's JSON into only those fields and diffs two views; the node sends them and `Client::pipeline_run_events` (`meroctl cloud compute pipeline watch`) reads them. A key set test pins each event's fields, so a new record field never reaches a stream.

Runtime and routes (`transport.rs`): `Transport` is everything that is not a
route: the attested, sealed channel (`SealedTransport::attested`), the
credential and the `401` refresh above, error mapping (`answer`, `api_error`,
`sealed_error`), the two-round approvals (`Transport::approved`: a `412
CONFIRM_REQUIRED` answered with a passkey's assertion, `confirm`; a `428
OPERATOR_SIGNATURE_REQUIRED` with the operator's signature, `operatorProof`;
`confirmed` is the passkey-only form) and SSE decoding (`Transport::events`). Its
route-facing surface is `send(Request) -> reqwest::Response` (any status),
`json(Request)`, `approved(Request, passkey, operator)` and `events(Request)`,
where `Request` is method, path, query, headers, `Body` (`Empty`, `Json`, `Bytes`)
and `Credential` (`Held`, the transport's own and refreshed; `Authorization`, a
caller's value passed as given; `Anonymous`). `meroctl proxy` forwards plain HTTP
through `Transport::send`. mero-js (`src/runtime/`) and calimero-client-py
(`calimero_client_py/sealed.py`, an httpx `SealedTransport`) have the same split.

The route layer is generated from the node's OpenAPI document
(`docs/public/openapi.json`) by `calimero-client-gen` (`crates/client/gen`), as
mero-js (`sdks/clients/mero-js/scripts/gen-methods.mjs`), calimero-client-py
(`sdks/clients/mero-py/scripts/generate_openapi_client.py`) and the Kotlin SDK
(`sdks/clients/mero-kotlin/codegen/facade.py`)
generate theirs, and checked in under `src/generated/` (never edited by hand):

- `routes.rs`: one async method per operation on its `x-calimero-group`'s
  accessor, `client.public()`, `auth()`, `orgs()`, `apps()`, `packages()`,
  `consent()`, `deployments()`, `ops()`. Names are the other SDKs': the
  operationId in snake case without a first word that repeats the group
  (`org_get` is `orgs().get`), unless the rest is a keyword (`app_move`) or
  another method's name; `intents` is `apps().call`, `views` is `apps().view`.
  Arguments are the path parameters, then the JSON body's fields and the query
  (required first), flat; a body that would make more than six arguments, is not
  one plain object, is open, or shares a parameter's name is taken whole as its
  type (`apps().create(AppCreateRequest { .. })`). A raw body is `bytes` (and
  `content_type` for `*/*`), a binary answer `Vec<u8>`, a `text/plain` one a
  `String`. The answer is the route's type; a refusal is `Error`.
- From the extensions: `x-calimero-step-up` adds `passkey: Option<&mut dyn
  Passkey>` (`None` sends as is and returns the `412`; `confirm` is never an
  argument; a route that answers bytes sends it through `route::bytes_confirmed`), `x-calimero-operator` adds `operator: Option<&OperatorSigner>`
  (`operatorProof` likewise), `x-calimero-retry-safe` resends while
  `Error::is_unavailable` (`retry_unavailable`) unless approving, with the
  `x-calimero-retry-requires` key made when none is given (`new_call_key`), and
  `x-calimero-sealed: false` (`/health`, `/attestation`) goes in the clear
  (`route::clear`). Event streams are not methods: `Client::events`,
  `Client::presence_stream`, and live views (`watch.rs`): `Client::watch_stream`,
  `add_watch` (with an optional `intervalMs`), `remove_watch`, and `Client::watch`, which
  resumes or re-registers one watch across reconnects and yields `WatchNotice::Answer`
  (the pushed answer), `Failed`, `Changed` (too large to push: re-read) and `Ended`.
- `types.rs`: components keep their names; inline schemas are named after where
  they are (`{Operation}Request`, `{Operation}Response`, then each property).
  Absent is `Option<T>`; absent or `null` is `Option<Option<T>>` (and an optional
  `Value` keeps a sent `null`), both through `route::present`; an answer that
  is only `null` (`type: null`) is `()`. A struct an answer
  reaches keeps unnamed fields in `extra`, so re-serializing loses nothing; a
  struct only requests carry whose schema is closed (`additionalProperties:
  false`, and no answer or `x-calimero-error-details` reaches it) is
  `#[serde(deny_unknown_fields)]`, so a body read from a caller's JSON
  (`meroctl ops set-quotas`) refuses a misspelled key as the node would; a
  string enum keeps an unknown value in `Other(String)`. `Assertion`,
  `Registration`, `Session`, `AttestationDoc`, `Governance`, `Receipt` and
  `Release` are the client's own types (`pub use`), so what `attest` checks is
  what the routes answer. `Error` is not generated: every refusal is `Error`.

The hand-written flows are built on the generated methods: `sign_up*`,
`sign_in*`, `add_passkey`, `start_recovery` (passkey and recovery ceremonies),
`verify_app_cluster` (attestation), `upload_file` (`files.rs`), and the event
streams. Every other route is a generated method; a route no method fits (an
`internal/*` route, or a request a test makes malformed on purpose) is a raw
`Request` through `client.transport()` (`json`, `confirmed`, `approved`). The
node's tests read a typed answer as JSON with `wire` and write a typed request
as JSON with `typed` (`crates/node/tests/harness/cluster.rs`,
`tests/it/common.rs`), which panics if the type would drop any of it.

A route change regenerates the document and then this layer, in the same change:

```bash
UPDATE_OPENAPI=1 cargo test -p calimero-node --lib openapi
cargo run -p calimero-client-gen
```

`the_checked_in_client_is_what_the_document_generates` (in `crates/client/gen`,
run by CI's workspace tests) regenerates into a temporary directory and fails
while the checked-in code differs. Tests of the generated layer against a node:
`crates/node/tests/it/generated_routes.rs` (a step-up route, an operator route, raw
bodies, an explicit `null`).

The command line over this client is `meroctl` (`crates/meroctl`).

```bash
cargo test -p calimero-client
cargo test -p calimero-client-gen      # the generated layer is current
cargo test -p calimero-node --test it generated_routes::
```
