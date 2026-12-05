# calimero-sealed

The sealed transport (wire format v2) between clients and the node.

- `server`: `SealedTransport` (per-process X25519 key, never persisted) and the
  `intercept` middleware. **Wrap the router from outside** (`tower::Layer::layer`
  on the router), never `Router::layer`: the opened request must be routed afresh.
- `client`: `SealedTransport` that seals `reqwest::Request`s; the key comes from
  `with_key` or an `Attest` implementation that verifies the node's quote.
- The wire format is byte-compatible with mero-js `src/sealed/`; change both or neither.
- **Paths**: `/sealed/handshake` and `/sealed`, and nothing else. The paths
  of 1.0.0-rc.24 and earlier, `/sealed/v2/handshake` and `/sealed/v2`
  (served deprecated from rc.25 to rc.29), are gone from both halves: the
  server passes them by like any other path, and the client never tries them,
  so it reaches nodes of rc.25 and later only (a hard cutover for clients that
  still post to `/sealed/v2`; `crates/node/api-deprecations.toml`). Tests:
  `a_session_opens_at_the_current_paths`,
  `a_client_does_not_fall_back_to_the_v2_paths`,
  `the_v2_paths_are_not_the_envelopes`.
- **Identified sessions** (handshake version 3, `Noise_IK_25519_AESGCM_SHA256`,
  `identity.rs`): a node calling a peer proves its own transport key
  (`client::SealedTransport::identified_as`, `server::SealedTransport::static_key`);
  the server puts the proven key on every request of that session as a
  `PeerKey` extension, set last so nothing upstream chooses it, and removes
  one on an anonymous session. A low-order static key is refused. No fallback
  to NK. Peers only: clients stay on NK, so mero-js is unaffected. Tests:
  `an_identified_session_names_its_caller`,
  `an_identified_handshake_with_another_nodes_key_is_refused`.
- **Session on the request**: `intercept` puts the session an opened request
  came in on it as a `SealedSession` extension, set last like `PeerKey`, and on
  no plain request; the node keys per-client limits on it (anonymous passkey
  ceremonies). Test: `an_opened_request_names_its_session`.
- **Limits apart** (`server::handshake`, `session::Sessions`): identified
  handshakes that prove their caller a node of the cluster draw on their own
  token bucket (`IDENTIFIED_HANDSHAKES_PER_SECOND`) and their sessions on their
  own cap (`MAX_IDENTIFIED_SESSIONS`), so a flood of anonymous handshakes
  neither starves peers' handshakes nor evicts their sessions. The proof is the
  outer header `x-calimero-peer-proof` (`identity::PEER_PROOF_HEADER`): unix
  seconds and an HMAC-SHA256 over them and the handshake body under
  `PeerProofKey`, which the node derives from K_c (`SealedOptions::peer_proof`,
  `client::SealedTransport::identified_as`); within two minutes of the
  server's clock, each proof counted once. The version byte alone proves
  nothing: an identified handshake without a valid proof is charged to the
  anonymous bucket and its session held among the anonymous ones (it still
  names its `PeerKey`). A header, not the body, so nodes that do not read it
  still serve the handshake, and mero-js (NK only) is unaffected. At most a
  handshake's length and one MAC are checked before the limit. Tests:
  `a_flood_of_anonymous_handshakes_leaves_peers_their_own`,
  `a_flood_of_strangers_identified_handshakes_leaves_peers_their_own`,
  `server::tests::a_peer_proof_counts_once_under_its_cluster_key_while_fresh`,
  `session::tests::anonymous_sessions_never_displace_a_peers`.
  The anonymous rate is `SealedOptions::handshakes_per_second` (`None`:
  `HANDSHAKES_PER_SECOND`, burst twice it), merod's
  `--sealed-handshakes-per-second`; the client tries a `busy` handshake again
  up to five times. Test: `a_rush_of_clients_past_the_handshake_rate_all_open_their_sessions`.
- **Which session a full table drops** (`session::displaced`): one that never
  carried a request first; then, while sessions younger than
  `ESTABLISHED_AFTER` (5 minutes) fill a quarter of the table (`YOUNG_SHARE`),
  the least recently used young one; else the least recently used of all. A
  flood can only make young sessions, so it displaces its own, and an honest
  session idle for minutes survives it (before, a flood at the handshake rate,
  each session used once, evicted every session idle longer than about
  164 s). Below the young share a new client is not the one the next
  handshake displaces. Residual risk, decided: the node sees no client address
  (behind the operator's TLS front every connection is the front's, and no
  route reads `ConnectInfo`), so it cannot bound handshakes per source, and a
  sustained anonymous flood still spends the anonymous bucket and refuses
  other clients' new sessions `busy`; a flooder that keeps each of its sessions
  in use for five minutes displaces established sessions at most about a
  quarter of the table per five minutes. Per-source limits belong at the
  operator's front. Tests: `session::tests::a_flood_of_used_sessions_leaves_established_ones`,
  `session::tests::a_new_session_in_a_full_table_of_established_ones_stays`.
- A refused envelope (`Refusal`: too large, unknown session, busy) is answered in
  the clear, after the rest of its body is read and dropped (`discard`, up to
  `MAX_DISCARDED_BYTES`): a server that answers and closes with the body unread
  resets the connection, and a client still sending never sees the answer.
  Regression: `a_request_past_the_cap_is_answered_after_it_is_sent`.
- **A resend runs at most once** (`client::SealedTransport::execute`,
  `server::claim_resent`, `session::Sessions::claim_resent`): `unknown_session`
  comes in the clear, so a relay can forge it after the node ran the request.
  The client sends the request again in a new session only with the inner
  header `x-calimero-sealed-resend-of` (`RESEND_OF_HEADER`): the original
  session id, request id and an AES-GCM tag over them under the original's
  request key (nonce index `0xFFFFFFFF`, which no request uses). The node runs
  the resend only if the original cannot have run: a live original that did
  not receive the id has it spent (so a held-back original is refused
  `replayed_request`); one that did, or a session dropped early whose highest
  admitted id reaches it (`Sessions::gone`, kept until the lifetime would have
  ended), refuses it `409 resent_request_may_have_run`; a session the node
  knows nothing of (it restarted) lets it run. The node strips the header. The
  client does not resend at all once the original session's lifetime may be
  over. An inner header, so an older node passes it by and an older client
  resends as before. Residual: a node that ran the request and then restarted
  before the resend, or `gone` flushed past `MAX_GONE` sessions dropped early,
  still runs it again. mero-js, mero-swift and mero-kotlin send the same
  header on their resend (mero-py uses this client). Tests: `a_forged_unknown_session_does_not_run_a_request_twice`,
  `session::tests::a_resend_runs_only_if_its_live_original_did_not`,
  `session::tests::a_resend_from_a_dropped_session_runs_only_past_what_it_admitted`.

- `file` and `wrap`: what the node and the client share about app files, which are not transport.
  `file.rs` holds the segments (`SEGMENT_BYTES`, `SegmentWriter`, `SegmentReader`, `file_id`): a file is its bytes cut into 16 MiB segments named by their SHA-256, not encrypted on its own; and the AES-256-GCM STREAM (`FileSealer`, `FileOpener`) that only the recovery disk, outside the TD, uses.
  `wrap.rs` holds the AES-GCM key-wrap helpers the node's job wrap of a run's noise seed uses, over `derive_shared`.

Removed relative to the server copy: forward-auth, admin-path inner scopes and
prometheus metrics (plain atomic counters instead).

Tests: `cargo test -p calimero-sealed` (round trip, SSE frames, stale key, required mode,
an oversized request answered `413`).

Bench: `cargo bench -p calimero-sealed --bench sealed` (`benches/sealed.rs`): one
request sealed and opened both ways over loopback, at 1 KiB, 64 KiB and 1 MiB,
beside the same request sent plain to the same server (the envelope's cost, not
HTTP's). The session is opened before timing, as one lasts.
