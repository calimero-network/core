# Post-quantum migration

Why: a recorded X25519 exchange opens once a cryptographically relevant
quantum computer (CRQC) exists ("harvest now, decrypt later"), and NSA's CNSA
2.0 asks for ML-KEM and ML-DSA. Every change here is **hybrid**: the classic
primitive stays, and the result holds while either the classic or the
post-quantum half holds. Nothing classic is removed; old data and old peers
keep working through the readers and fallbacks each section names.

This page pins the formats every implementation (Rust, mero-js, mero-py,
mero-kotlin, mero-swift, mero-kms, app-registry) must produce byte for byte.

## Primitives

| Name | Definition | Library (Rust / JS / Kotlin / Swift) |
| --- | --- | --- |
| ML-KEM-1024 | FIPS 203 | aws-lc-rs / `@noble/post-quantum` `ml_kem1024` / BouncyCastle / CryptoKit `MLKEM1024` |
| X-Wing | draft-connolly-cfrg-xwing-kem (X25519 + ML-KEM-768), the version RustCrypto `x-wing` 0.1 and `@noble/post-quantum` implement; a 32-byte private seed, 1216-byte public key, 1120-byte ciphertext, 32-byte secret. Implementations prove they agree on the draft's test vectors. | `x-wing` / `@noble/post-quantum` |
| ML-DSA-65 | FIPS 204, pure (not HashML-DSA), empty context string; key pair from a 32-byte seed ξ (`KeyGen_internal`) | aws-lc-rs `PqdsaKeyPair::from_seed` / `@noble/post-quantum` `ml_dsa65` / BouncyCastle / CryptoKit `MLDSA65` |

### Hybrid signature (`ed25519+ml-dsa-65`)

One 32-byte secret `S` makes both keys, so every place that stores or shows a
seed keeps doing so unchanged:

```text
ed25519 seed    = S
ml-dsa-65 seed  = HKDF-SHA256(salt = "calimero.hybrid-signature.v1", ikm = S, info = "ml-dsa-65", L = 32)
public key      = ed25519_pk (32) || ml_dsa_65_pk (1952)              = 1984 bytes
signature       = ed25519_sig (64) || ml_dsa_65_sig (3309)            = 3373 bytes
```

Both halves sign the same message bytes (each domain's existing message,
with its domain label raised, below). A verifier requires **both** halves to
verify; there is no "either". ML-DSA signing may be hedged (randomized):
signatures are not compared byte for byte, keys are. The one exception is a
bundle's manifest: `calimero-bundle` (RustCrypto `ml-dsa`) and mero-js sign it
with FIPS 204's deterministic variant, because a node compares a reinstalled
release by its bytes (`that version is installed with other contents`), and a
release signed again must stay the same release, as it was with Ed25519 alone.
The manifest vector `crates/bundle/tests/fixtures/hybrid-manifest-v1.json` is
therefore reproduced byte for byte by both.

### Hybrid ephemeral key agreement

Where X25519 already authenticates an exchange (the sealed channel, the KMS
release), ML-KEM-1024 is added beside it and its secret mixed into the key
derivation together with the transcript. Where data is sealed to a holder's
long-lived key (recovery disk), the KEM is X-Wing.

## 1. Sealed channel (done: `crates/sealed`)

Handshake versions `0x04` (NK) and `0x05` (IK), prologue
`calimero/sealed-http/v2+mlkem1024`:

```text
request   version || transport_pk(32) || Noise message 1, payload = ML-KEM-1024 encapsulation key (1568)
response  version || Noise message 2, payload = session_id(16) || lifetime (u32 BE) || ML-KEM-1024 ciphertext (1568)
keys      prk = HKDF-Extract(salt = Noise handshake hash h, ikm = k_req || k_resp || ml_kem_secret)
          request key  = HKDF-Expand(prk, "calimero/sealed-http/hybrid-mlkem1024/v1 request", 32)
          response key = HKDF-Expand(prk, "calimero/sealed-http/hybrid-mlkem1024/v1 response", 32)
          (k_req, k_resp) = Noise Split() raw keys; h read after message 2
exchange  unchanged (envelope version byte 0x02)
```

A node of an earlier release answers `400 malformed`; a client in `Prefer`
mode then opens a classic session (asked again once the transport key
changes), `Require` refuses, `Off` never asks. SDK clients (mero-js,
mero-kotlin, mero-swift) default to `Prefer`.

### Downgrade protection

The refusal comes in the clear, so an active attacker could forge it against
a current node and record a classic session. The signal that tells the two
apart travels inside the channel
([Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)):

```text
node      every sealed response head ends in ["x-calimero-pq", "handshake"]
          (set last by the sealed server, replacing any the route set)
client    Prefer, hybrid refused (malformed / unsupported_version):
            open classic, send sealed GET /health in it before anything of the caller's
            head lists "handshake"  -> drop the session, DowngradeDetected, try hybrid next time
            head without it         -> earlier release: classic until the transport key changes
            no sealed answer        -> error
          Off: no probe; Require: no fallback
peers     Require once the cluster brings hybridSignatures (1.0.0-rc.41, the
          hybrid handshake's release); Prefer with the probe before
receipts  the entry node fetches each replica's purpose=receipts&hybrid=true
          attestation through its sealed peer channel, so hybrid=true cannot be
          stripped on the way
```

Every client of the wire format does the same: `calimero-sealed` (and so
`meroctl`, peers and mero-py), mero-js, mero-kotlin and mero-swift. A client
that predates the header ignores it.

## 2. Recovery disk (`.rbak` format 2; done: `calimero_client::recovery`, mero-js, mero-py)

- A holder's backup key may be an **X-Wing public key** (1216 bytes, 2432 hex)
  as well as an X25519 one (32 bytes, 64 hex). Setting an X-Wing key is a
  `Feature` (`HybridBackupKeys`), refused `409 FEATURE_NOT_ACTIVE` below it.
- Clients make X-Wing key pairs by default; the private half is the 32-byte
  X-Wing seed, written as before (64 hex).
- A file sealed to an X-Wing key is format 2, magic `calimero.recovery-backup.v2\n`,
  signing label `calimero.recovery-backup.v2\0`; its data key is sealed with
  RFC 9180 HPKE base mode, KEM X-Wing (`kem_id` 0x647a), HKDF-SHA256, AES-256-GCM,
  info `calimero.recovery-backup.v2`, aad `calimero.recovery-backup.key.v2`.
  `enc` is the 1120-byte X-Wing ciphertext. Header fields are format 1's plus
  `kem: "x-wing"`. A file sealed to an X25519 key stays format 1.
- Readers open format 1 and 2 (and, since the hybrid receipt key, format 3:
  format 2 signed by both halves, section 4).
- `kem_id` 0x647a is X-Wing's in the draft's "Use in HPKE" section and IANA's
  HPKE KEM registry; HPKE takes X-Wing's own 32-byte secret as the KEM's
  shared secret (no DHKEM extract-and-expand). The `hpke` crate (0.13) has no
  X-Wing KEM, so core runs the RFC 9180 base-mode key schedule itself
  (`crates/client/src/recovery/hpke_base.rs`, tested on RFC 9180's DHKEM(X25519)
  vectors). RustCrypto `hpke` 0.15.2, whose X-Wing KEM uses `kem_id` 0x647a
  (citing draft-ietf-hpke-pq-03), opens `crates/client/tests/fixtures/recovery-v2.json`
  to its data key, so the hand-written schedule is that crate's HPKE; moving
  format 1 and 2 onto hpke 0.15 would drop both the hand-written schedule and
  the `x25519-dalek@2` skip in `deny.toml`. RustCrypto `x-wing` 0.1.1 implements draft 06 and
  `@noble/post-quantum` 0.7.1 (`ml_kem768_x25519`) draft 10; both pass the
  draft-06 vectors (`crates/client/tests/fixtures/x-wing-draft-06.json`), and
  mero-py's decapsulation is written over `cryptography` (47+) ML-KEM-768.
  The interop vector is `crates/client/tests/fixtures/recovery-v2.json`.

## 3. KMS key release (`sealed-key/v3`)

`/attest` reports capability `pq/v1` (committed through `attest_binding_v2`'s
capability list). With it, the node's one-time key is its X25519 key **and**
an ML-KEM-1024 encapsulation key:

```text
get-key report_data = challenge_nonce || SHA256(REQUEST_DOMAIN_V3 || seal_to || ml_kem_ek || peer_id [|| rollback node id])
KMS                   (ct, ss) = ML-KEM-1024.Encaps(ml_kem_ek)
aead key            = HKDF-SHA256(salt = challenge_nonce,
                                  ikm  = X25519(kms_sk, seal_to) || ss,
                                  info = SEAL_DOMAIN_V3 || kms_pk || seal_to || SHA256(ml_kem_ek) || SHA256(ct) || peer_id)
sealed              = AES-256-GCM(aead key, 12-byte nonce, aad = peer_id, key hex or v2's record)
request             adds mlKemEncapsulationKey (base64), and signs mlKemEncapsulationKeySha256Hex
response            adds mlKemCiphertext (base64)
```

`*_V3` domains are `mero-kms/sealed-get-key/v3`, `mero-kms/sealed-key/v3`. A
v3 release seals what v1 or v2 would (the key hex, or with `rollbackNodeId` the
record with the counters and the session). The node asks for `pq/v1` with
`/attest`'s `acceptCapabilities: ["pq/v1"]`; mero-kms reports it only then, so
a node that predates it still gets `["rollback/v1"]`, and a KMS without `pq/v1`
is spoken to in v1 or v2 as before. A relay that drops `acceptCapabilities`
gets the same answer as an older KMS, so a release whose signed policy lists
`pq/v1` in `kms.required_capabilities` is refused without it. The KMS client's
TLS uses rustls' aws-lc-rs provider, offering `X25519MLKEM768` first
(section 5).

## 4. Signatures

| Domain | Key | Change |
| --- | --- | --- |
| Session tokens | node receipt key | **Done** (feature `hybridSignatures`, 1.0.0-rc.41): token `v3.<claims>.<hybrid sig>`, label `calimero.session.v3\0`, issued once the cluster brings the feature, v2 and v3 both verified; the receipt key's ML-DSA half is bound in its attestation (`receipt-key.v4`, asked with `hybrid=true`); verified tokens are cached by hash until expiry (`MAX_VERIFIED_SESSIONS`) so a request pays one lookup, not a verification ([Hybrid session tokens](https://calimero-network.github.io/core/protocol/identities/#hybrid-session-tokens)) |
| Receipts | node receipt key | **Done**: hybrid signature (`hybridSignature`) beside the Ed25519 one on call and view receipts, pipeline receipts and account proofs, added when the request asks with `x-calimero-signatures: ed25519+ml-dsa-65` (their readers before it refuse unknown fields); calimero-client, mero-js, mero-kotlin and mero-swift ask, and require hybrid from a replica whose attestation named a hybrid key |
| Recovery headers | node receipt key | **Done**: `.rbak` format 3 (magic and label `calimero.recovery-backup.v3`), format 2's layout with the ML-DSA half after the Ed25519 signature (3373 bytes in all) and the hybrid key in the header (`signingKeyHybrid`); written to an X-Wing key once the cluster brings `hybridSignatures`, its attestation the `hybrid=true` one (`receipt-key.v4`); calimero-client, meroctl, mero-js and mero-py read formats 1, 2 and 3, and check the format-3 vector `recovery-v3.json` ([Recovery files](https://calimero-network.github.io/core/protocol/storage/#recovery-files)) |
| Cluster identity | `HMAC-SHA256(K_c, "calimero.cluster-identity.v1")` is `S` | **Done**: the leader sends the hybrid signature on assignments and bundles beside the Ed25519 one (`x-cluster-hybrid-signature`); a job node started with the 3968-hex hybrid `--cluster-identity` requires both; `GET /ops/cluster` names `identityHybrid` once the cluster brings `hybridSignatures`; `purpose=orchestrator&hybrid=true` quotes bind the hybrid key (`orchestrator.v2`) ([The hybrid cluster identity](https://calimero-network.github.io/core/protocol/compute-actions/#the-hybrid-cluster-identity)) |
| Bundles (`.mpk`) (done: `calimero-bundle`, node, meroctl, mero-js, app-registry) | publisher seed `S` | `signature.hybrid` beside the Ed25519 signature, label `calimero.bundle.manifest.v2\0`; signer id stays the Ed25519 `did:key`; verified both halves when present; a signer's recorded hybrid key pins hybrid for its later releases (below) |
| Org recovery key (done: node, `calimero-client`, mero-js, mero-py, mero-kotlin, mero-swift) | owner's seed `S` (unchanged 64 hex) | public half 1984 bytes; recovery signatures hybrid, label `calimero.org-recovery.v2\0`; a hybrid key and a v2 signature are `Feature::HybridRecoveryKeys` (below) |

### Bundles

```json
"signature": {
  "algorithm": "ed25519", "publicKey": "<b64url 32>", "signature": "<b64url 64>",
  "hybrid": {
    "algorithm": "ed25519+ml-dsa-65",
    "publicKey": "<b64url 1984>",
    "signature": "<b64url 3373>"
  }
}
```

Both halves of `hybrid` sign `sha256("calimero.bundle.manifest.v2\0" ||
JCS(manifest without signature))`; the Ed25519 signature keeps signing the v1
payload, so a verifier that predates `hybrid` ignores it. A verifier that sees
`hybrid` requires the algorithm, `hybrid.publicKey[..32] == publicKey`, and
both halves. Stripping `hybrid` leaves a valid Ed25519 signature, so the
downgrade is closed by a **pin**, not by the signature: the node records the
verified key on the release (`PackageVersion.hybridKey`, gated by
`Feature::HybridPublisherKeys`, 1.0.0-rc.41) and refuses a new release by that
signer, of any package, without a hybrid signature under the recorded key
(`403 HYBRID_SIGNATURE_REQUIRED`); the registry pins per package the same way.
The development key's seed is public and is never pinned. `meroctl app sign`,
`app signer`, `app pack` (also `--dev`) and mero-js's `pack` sign hybrid. The
vector is `crates/bundle/tests/fixtures/hybrid-manifest-v1.json` (seed `07`×32).
`calimero-bundle` is published and so carries its own copy of the primitive,
checked against `crates/identity/tests/fixtures/hybrid-signature-v1.json`.

### Org recovery

```text
v2 message = "calimero.org-recovery.v2\0" || org || 0x00 || account || 0x00 || nonce
v2 signature = hybrid signature of the message (both halves sign it unhashed), base64url
```

| Stored key | v1 (Ed25519) | v2 (hybrid) |
| --- | --- | --- |
| Ed25519 | taken | taken, judged by its Ed25519 half |
| Hybrid | refused | taken when both halves verify |

An Ed25519 organization taking v2 lets a client always sign v2; registering
the hybrid key is what retires v1 for the organization. Setting a hybrid key
(`SetRecoveryKey`, `CreateOrg`) and starting with a v2 signature are
`Feature::HybridRecoveryKeys` (1.0.0-rc.41), `409 FEATURE_NOT_ACTIVE` below it;
clients sign v2 and fall back to v1 on that answer. The vector is
`crates/identity/tests/fixtures/org-recovery-v2.json`.

WebAuthn passkeys stay ES256/EdDSA until authenticators offer ML-DSA. TDX
quotes stay ECDSA P-256 (Intel's).

## 5. TLS (done: `calimero-utils-tls`)

Every HTTPS client core builds (outbound app calls, peers and job nodes,
the package registry, mero-kms, collateral sources, mero-tee release fetches,
`calimero-client`, `meroctl`, mero-py) takes its rustls configuration from
`calimero-utils-tls`: aws-lc-rs, key exchanges in this order:

```text
X25519MLKEM768, X25519, secp256r1, secp384r1
```

TLS 1.2 and 1.3, the Mozilla roots (`webpki-roots`) plus a client's extra
roots, HTTP/1.1. reqwest's own `rustls-tls` runs on ring (X25519 only), so
clippy's `disallowed-methods` (root `clippy.toml`, `crates/node/clippy.toml`)
refuses `reqwest::Client::new`, `reqwest::Client::builder`,
`reqwest::ClientBuilder::new` and `reqwest::get` outside
`calimero_utils_tls::http_client_with`. A server without ML-KEM negotiates
X25519 from the same hello; one with only NIST curves gets a
`HelloRetryRequest` for P-256. sigstore's TUF fetch (reqwest 0.13) already
runs on aws-lc-rs with rustls' `prefer-post-quantum` default. merod serves no
TLS; Traefik in the TD terminates it (mero-tee).

## 6. What a recording made before the migration opens

The migration protects what is sent after it; nothing protects a recording
made before it. An adversary who recorded traffic, and who holds the host's
disks (the cloud host is outside the TD's trust boundary), can later open with
a quantum computer:

| Recorded | Opens | Then |
| --- | --- | --- |
| A KMS release in `sealed-key/v1` or `v2` (and its TLS) | that release's K_r | `<data-dir>/cluster-key` and the backup directory's `cluster-key/{release}`, which K_r wraps: **K_c**, and with it every row, snapshot and backup of the cluster |
| A cluster-key delivery over a classic sealed session (`/internal/cluster-key/deliver`, IK version `0x03`) | **K_c** directly | as above |
| A recovery file of format 1 (HPKE to an X25519 backup key) | that file's data key | the app state, code and system slice the file holds |
| A client's classic sealed session | that session's requests and answers | nothing beyond them |

K_c is the one key whose exposure outlives the migration: it is not rotated in
place ([Keys and rotation](https://calimero-network.github.io/core/protocol/key-rotation/#what-does-not-rotate-yet)),
and every release wraps the same K_c. The way to a K_c no recording opens is a
cluster brought back from its recovery disk once every link that carries the
new key is hybrid: every node on 1.0.0-rc.41 or later, a mero-kms with `pq/v1`
that the release policy requires (`kms.required_capabilities`), X-Wing backup
keys, and recovery files of format 2 or 3. The operator procedure is
[Retire keys exposed before the post-quantum migration](https://calimero-network.github.io/core/operate/runbooks/#retire-keys-exposed-before-the-post-quantum-migration).
Rotating K_c in place (re-sealing every row and snapshot under a new key on a
live cluster) is not built yet; it would make that procedure a command.

## 7. Post-quantum only

A new cluster with no node, client or data from before 1.0.0-rc.41 starts every
node with `merod --post-quantum-only` (`Config::post_quantum_only`). Each
fallback above is then refused where the node first meets it, before anything
is proposed to a log:

| Fallback | On a post-quantum-only node |
| --- | --- |
| Sealed handshake `0x02`/`0x03` | `400 post_quantum_required` (`SealedOptions::post_quantum_only`); its own peer, job-node and key-delivery channels use `Require` |
| X25519 backup key (`/ops`, `/orgs/{org}`, `/auth` `backup-key`), `/recover/holder` of a holder sealed to one | `400 POST_QUANTUM_REQUIRED` |
| `.rbak` format 1 | never written (an X25519 key counts as none); format 3 from the start |
| Release without a hybrid signature, any signer | `403 HYBRID_SIGNATURE_REQUIRED` |
| Ed25519 recovery key, v1 recovery signature | `400 POST_QUANTUM_REQUIRED` |
| `v2` session token | never issued (v3 below `hybridSignatures` too), never taken; a peer attested without a hybrid key is refused |

It is a node setting, not a logged one: every refusal is judged by the node
that received the request, never in `apply`, so nodes that disagree never
diverge, and it reaches the sealed server and the key-delivery path, where no
system state exists yet. `GET /health` answers `postQuantumOnly: true`.
Unchanged: receipts stay hybrid on request (every current client asks, and a
receipt's verifier, not its signer, decides what it requires); the KMS
release is held to `pq/v1` by the signed release policy
(`kms.required_capabilities`), which every key fetch, `merod kms disk-key`
included, enforces; TLS. The operator's page is
[Post-quantum only](https://calimero-network.github.io/core/operate/deployment/#post-quantum-only).

## Costs

Measured in this repository (`cargo bench -p calimero-sealed`; primitives on
the same 4-vCPU host): ML-KEM-1024 encapsulation or decapsulation about 20 µs
(X25519 about 65 µs); a hybrid handshake 0.73 to 0.90 ms against 0.69 ms
classic, once per one-hour session; sealed requests unchanged. ML-DSA-65
signing about 170 µs, verification 50 to 75 µs (Ed25519 25 µs and 43 µs).
