# calimero-sealed

The sealed transport (wire format v2) between clients and the node.

- `server`: `SealedTransport` (per-process X25519 key, never persisted) and the
  `intercept` middleware. **Wrap the router from outside** (`tower::Layer::layer`
  on the router), never `Router::layer`: the opened request must be routed afresh.
- `client`: `SealedTransport` that seals `reqwest::Request`s; the key comes from
  `with_key` or an `Attest` implementation that verifies the node's quote.
- The wire format is byte-compatible with the SDK clients' (mero-js `src/sealed/`, mero-kotlin, mero-swift); change them together or not at all.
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
- **Hybrid handshake** (versions 4 and 5, `hybrid.rs`, [The sealed channel](https://calimero-network.github.io/core/protocol/networking/#the-sealed-channel)):
  NK or IK under prologue `calimero/sealed-http/v2+mlkem1024`, message 1 carrying an
  ephemeral ML-KEM-1024 encapsulation key (aws-lc-rs), message 2 the ciphertext after
  the lifetime; `hybrid::mix` derives the session keys from Noise's split, the ML-KEM
  secret and the handshake hash. The server answers all four versions and counts
  `SealedMetrics::hybrid_handshakes`. The client's `PostQuantum` (`.post_quantum(..)`)
  is `Prefer` by default: hybrid, classic with a node that answers it `malformed` or
  `unsupported_version` (a release before it), asked again when the transport key
  changes; `Require` refuses that fallback, `Off` never asks. The SDK clients
  (`sdks/clients/mero-js/src/sealed/hybrid.ts`,
  `sdks/clients/mero-kotlin/mero-core/src/main/kotlin/com/calimero/mero/tee/Hybrid.kt`,
  `sdks/clients/mero-swift/Sources/MeroKit/Tee/Hybrid.swift`) do the same, `postQuantum` `prefer` by default; each pins
  `hybrid::tests::the_mix_is_the_pinned_vector`. Tests: `sessions_are_hybrid_unless_turned_off`,
  `a_node_without_the_hybrid_handshake_gets_classic_only_when_preferred`,
  `a_hybrid_handshake_with_a_bad_kem_key_is_refused`.
- **Downgrade protection** ([Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)):
  the refusal of a hybrid handshake comes in the clear, so the server names its capabilities
  inside every sealed response head (`hybrid::CAPABILITIES_HEADER`, `x-calimero-pq: handshake`,
  set last by `SealedTransport::response_head` in place of any the route set), and a
  `Prefer` client whose hybrid handshake was refused sends a sealed `GET /health`
  (`client::PROBE_PATH`) in the classic session before anything of its caller's
  (`SealedTransport::probe`): an answer naming `handshake` drops the session with
  `client::DowngradeDetected`; one without it is an earlier release, kept classic until the
  transport key changes (one probe per transport key). `Off` sends none. The feature
  `testing` adds `server::SealedTransport::predating_hybrid`, a node of a release before the
  hybrid handshake (refuses versions 4 and 5 `malformed`, names no capability), which this
  crate's own tests take through a dev-dependency on itself. Tests:
  `a_forged_refusal_of_the_hybrid_handshake_is_detected` (a forging layer in front of a
  current node, anonymous and identified), `a_node_without_the_hybrid_handshake_gets_classic_only_when_preferred`
  (one probe, none with `Off`).
- **Post-quantum only** (`SealedOptions::post_quantum_only`, merod's `--post-quantum-only`):
  the server refuses handshake versions 2 and 3 `400 post_quantum_required` before the rate
  limit, so only hybrid sessions open; a `Prefer` client forced into the fallback fails there
  and sends nothing. Test: `a_post_quantum_only_node_opens_hybrid_sessions_only`.
- **Session on the request**: `intercept` puts the session an opened request
  came in on it as a `SealedSession` extension, set last like `PeerKey`, and on
  no plain request; the node keys per-client limits on it (anonymous passkey
  ceremonies). Test: `an_opened_request_names_its_session`.
- **Limits apart** (`server::handshake`, `session::Sessions`): identified
  handshakes draw on their own token bucket (`IDENTIFIED_HANDSHAKES_PER_SECOND`)
  and identified sessions on their own cap (`MAX_IDENTIFIED_SESSIONS`), so a
  flood of anonymous handshakes neither starves peers' handshakes nor evicts
  their sessions. The version byte picks the bucket, so at most a handshake's
  length is read first. Tests:
  `a_flood_of_anonymous_handshakes_leaves_peers_their_own`,
  `session::tests::anonymous_sessions_never_displace_a_peers`.
  The anonymous rate is `SealedOptions::handshakes_per_second` (`None`:
  `HANDSHAKES_PER_SECOND`, burst twice it), merod's
  `--sealed-handshakes-per-second`; the client tries a `busy` handshake again
  up to five times. Test: `a_rush_of_clients_past_the_handshake_rate_all_open_their_sessions`.
- A refused envelope (`Refusal`: too large, unknown session, busy) is answered in
  the clear, after the rest of its body is read and dropped (`discard`, up to
  `MAX_DISCARDED_BYTES`): a server that answers and closes with the body unread
  resets the connection, and a client still sending never sees the answer.
  Regression: `a_request_past_the_cap_is_answered_after_it_is_sent`.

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
HTTP's). The session is opened before timing, as one lasts. `handshake` times
opening a session, classic beside hybrid, each against a node of its own.
