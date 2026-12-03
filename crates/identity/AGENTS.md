# calimero-identity

Identity: WebAuthn passkeys for people, API keys for
machines, short session tokens any node verifies, and step-up consent challenges.

- Pure logic: no storage. The node keeps accounts, credentials, API-key
  hashes and revocations in the system group.
- `webauthn.rs`: registration and assertion verification, ES256 and EdDSA via
  `ring`; attestation statements are not checked (passkeys use `none`).
  A sign counter that does not advance is refused unless both are zero.
  A registration whose credential id is past `MAX_CREDENTIAL_ID_BYTES` (1023,
  WebAuthn's bound) is refused. Test: `a_credential_id_past_webauthns_bound_is_refused`.
  A ceremony whose client data says it ran in a cross-origin frame
  (`crossOrigin: true`, or a `topOrigin` other than its `origin`) is refused
  there (`check_client_data`); `verify_consent`, `verify_sign_in` and
  `signed_by` do not read those fields. Test:
  `refuses_a_ceremony_made_in_a_cross_origin_frame`.
- Session tokens: `v2.<claims b64url>.<Ed25519 b64url>` (`mint_session`)
  over `"calimero.session.v2\0" || claims`, and `v3.<claims b64url>.<hybrid
  b64url>` (`mint_session_v3`, a `hybrid::HybridKeyPair`) over
  `"calimero.session.v3\0" || claims`, signed by the issuing node's attested
  receipt key; the claims name the node and its key. `verify_session` takes
  `IssuerKeys { ed25519, hybrid }` and reads both versions; a v3 token needs
  the hybrid key, whose Ed25519 half must be `ed25519`, and both halves to
  verify. `session_version` tells them apart; a token past
  `MAX_SESSION_TOKEN_BYTES` (8 KiB; a v3 token is about 4.8 KB) is refused
  unread. Which issuer may vouch for an account, and which version it may
  send, is the node's to judge. `app` binds a session to a package's
  frontend; `origin` names the registered web origin that opened it (the node
  ends it when the origin is removed). Tests: `node_signed_session_tokens`,
  `a_v3_token_needs_both_halves_of_the_issuers_hybrid_key`.
- `cache.rs`: `VerifiedSessions`, tokens that verified, by SHA-256, until
  they expire, at most `MAX_VERIFIED_SESSIONS` (16384; expired ones go first,
  then the soonest to expire). Test:
  `a_verified_token_is_held_until_it_expires_and_the_cache_stays_bounded`.
  `cargo bench -p calimero-identity --bench sessions` measures v2 verify, v3
  verify and a v3 hit (about 52 µs, 107 µs and 4 µs on the 4-vCPU dev host).
- `hybrid.rs`: the hybrid signature `ed25519+ml-dsa-65`
  ([design](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65)):
  one 32-byte secret `S` is the Ed25519 seed and, through HKDF-SHA256, the
  ML-DSA-65 seed (aws-lc-rs); public key 1984 bytes, signature 3373, and
  `HybridPublicKey::verify` requires both halves. The cross-language vector is
  `tests/fixtures/hybrid-signature-v1.json` (S = 0x07 × 32), checked by
  `tests/hybrid_vector.rs` (`UPDATE_HYBRID_VECTOR=1` rewrites it and its
  SDK copies, which the test holds equal: mero-js
  `src/crypto/hybrid-signature-v1.json`, mero-kotlin
  `mero-core/src/test/resources/fixtures/hybrid-signature-v1.json`, mero-swift
  `Tests/MeroKitTests/Fixtures/hybrid/hybrid-signature-v1.json`).
- `verify_consent`: the part of a step-up assertion every replica can check
  from the system state alone (credential, challenge, UP and UV, signature),
  so the node checks a logged consent where the command applies; origin, RP id
  and the counter stay with `verify_assertion` on the node that took it. Test:
  `a_consent_verifies_from_public_data_only`. `verify_sign_in` is the same
  check with presence only (a sign-in or sign-up asks no verification), and
  `assertion_counter` answers the counter a genuine assertion carries,
  whatever its challenge (what proves `SetSignCount`). Test:
  `a_sign_in_and_a_counter_verify_from_public_data_only`.
- `confirm_challenge`: what a passkey signs to approve one `#[app::confirm]` call.
- `new_recovery_code` / `normalize_recovery_code`: an account recovery code,
  160 random bits as Crockford base32 in groups of four, read back however it
  is typed (at most `MAX_RECOVERY_CODE_CHARS`). Test:
  `a_recovery_code_reads_back_however_it_is_typed`.
- Feature `testing`: `SoftAuthenticator`, an in-memory ES256 passkey.
- `recovery.rs`: an organization's recovery key (Ed25519; the owner keeps the
  seed, the node stores the public half). `sign_recovery`/`verify_recovery`
  over `"calimero.org-recovery.v1\0" || org || 0 || account || 0 || nonce`;
  the seed is written as 64 hex digits in groups of eight (`seed_text`,
  `parse_seed`). mero-js and calimero-client-py sign the same bytes; the
  pinned vectors are in `the_wire_bytes_are_pinned_for_the_clients`.
  The same seed makes a hybrid key (`recovery_hybrid_public`, 1984 bytes) and
  v2 signatures (`sign_recovery_v2`, the hybrid signature over the message
  labelled `"calimero.org-recovery.v2\0"`); `RecoveryKey` is either kind, a
  hybrid key takes only v2 and an Ed25519 key takes v1 or v2 by its Ed25519
  half ([Hybrid recovery keys](https://calimero-network.github.io/core/protocol/organizations/#hybrid-recovery-keys)).
  Vector: `tests/fixtures/org-recovery-v2.json`
  (`the_v2_wire_bytes_are_pinned_for_the_clients`, `UPDATE_RECOVERY_V2_VECTOR=1`
  rewrites it); every SDK repeats it.

Tests: `cargo test -p calimero-identity`.
