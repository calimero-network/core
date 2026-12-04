# Post-quantum migration

Why: a recorded X25519 exchange opens once a cryptographically relevant
quantum computer (CRQC) exists ("harvest now, decrypt later"), and NSA's CNSA
2.0 asks for ML-KEM and ML-DSA. Every change here is **hybrid**: the classic
primitive stays inside the construction, and the result holds while either the
classic or the post-quantum half holds. From 1.0.0-rc.41 each construction keeps
**only** its hybrid form: the classic form (X25519 or Ed25519 alone) is refused,
not kept as a fallback (section 7). rc.41 is a hard cutover (it reads no rc.40
data and shares no group with an rc.40 node), so the only classic artefacts left
are ones that arrive from outside: older SDKs, Ed25519-only releases, format-1
recovery files and mero-kms releases without `pq/v1`.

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

The classic handshakes (`0x02` NK, `0x03` IK) are refused `400
post_quantum_required`, and every client (`calimero-sealed`, so `meroctl`, peers
and mero-py; mero-js, mero-kotlin, mero-swift) opens only `0x04`/`0x05`. There
is no fallback, so nothing to downgrade to: a client treats any refusal of its
hybrid handshake as an error, and no in-channel signal (the `x-calimero-pq`
header and the `GET /health` probe of earlier drafts) is needed
([Post-quantum only](https://calimero-network.github.io/core/protocol/networking/#post-quantum-only)).

## 2. Recovery disk (`.rbak` formats 2 and 3; done: `calimero_client::recovery`, mero-js, mero-py)

- A holder's backup key is an **X-Wing public key** (1216 bytes, 2432 hex).
  An X25519 key (32 bytes, 64 hex) is refused `400 POST_QUANTUM_REQUIRED`.
- Clients make X-Wing key pairs only; the private half is the 32-byte X-Wing
  seed (64 hex).
- A file sealed to an X-Wing key is format 2, magic `calimero.recovery-backup.v2\n`,
  signing label `calimero.recovery-backup.v2\0`; its data key is sealed with
  RFC 9180 HPKE base mode, KEM X-Wing (`kem_id` 0x647a), HKDF-SHA256, AES-256-GCM,
  info `calimero.recovery-backup.v2`, aad `calimero.recovery-backup.key.v2`.
  `enc` is the 1120-byte X-Wing ciphertext. Header fields are format 1's plus
  `kem: "x-wing"`.
- Nodes write format 3 (format 2 signed by both halves of the hybrid receipt
  key, section 4). Readers open formats 2 and 3; format 1 (HPKE to an X25519
  key, releases before 1.0.0-rc.41) is refused.
- `kem_id` 0x647a is X-Wing's in the draft's "Use in HPKE" section and IANA's
  HPKE KEM registry; HPKE takes X-Wing's own 32-byte secret as the KEM's
  shared secret (no DHKEM extract-and-expand). The `hpke` crate (0.13) has no
  X-Wing KEM, so core runs the RFC 9180 base-mode key schedule itself
  (`crates/client/src/recovery/hpke_base.rs`, tested on RFC 9180's DHKEM(X25519)
  vectors). RustCrypto `hpke` 0.15.2, whose X-Wing KEM uses `kem_id` 0x647a
  (citing draft-ietf-hpke-pq-03), opens `crates/client/tests/fixtures/recovery-v2.json`
  to its data key, so the hand-written schedule is that crate's HPKE; moving
  onto hpke 0.15 would drop the hand-written schedule. RustCrypto `x-wing` 0.1.1 implements draft 06 and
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
v3 release seals the key hex, or with `rollbackNodeId` the record with the
counters and the session. The node asks for `pq/v1` with `/attest`'s
`acceptCapabilities: ["pq/v1"]` and takes only a KMS that reports exactly
`["rollback/v1", "pq/v1"]`: one without `pq/v1`, or one a relay kept from
reporting it by dropping `acceptCapabilities`, gets no key request, whatever the
signed policy's `kms.required_capabilities` says (it can require more, never
less). `sealed-key/v1` and `v2` (X25519 alone) are neither asked for nor opened. The KMS client's
TLS uses rustls' aws-lc-rs provider, offering `X25519MLKEM768` first
(section 5).

## 4. Signatures

| Domain | Key | Change |
| --- | --- | --- |
| Session tokens | node receipt key | **Done**: token `v3.<claims>.<hybrid sig>`, label `calimero.session.v3\0`, the only version issued or taken (`v2`, Ed25519 alone, is refused `401`); the receipt key's ML-DSA half is bound in its attestation (`receipt-key.v4`, always); verified tokens are cached by hash until expiry (`MAX_VERIFIED_SESSIONS`) so a request pays one lookup, not a verification ([Hybrid session tokens](https://calimero-network.github.io/core/protocol/identities/#hybrid-session-tokens)) |
| Receipts | node receipt key | **Done**: hybrid signature (`hybridSignature`) beside the Ed25519 one on every call and view receipt, pipeline receipt and account proof; calimero-client, mero-js, mero-kotlin and mero-swift require it, both halves |
| Recovery headers | node receipt key | **Done**: `.rbak` format 3 (magic and label `calimero.recovery-backup.v3`), format 2's layout with the ML-DSA half after the Ed25519 signature (3373 bytes in all) and the hybrid key in the header (`signingKeyHybrid`); what every node writes, its attestation `receipt-key.v4`; calimero-client, meroctl, mero-js and mero-py read formats 2 and 3, and check the format-3 vector `recovery-v3.json` ([Recovery files](https://calimero-network.github.io/core/protocol/storage/#recovery-files)) |
| Cluster identity | `HMAC-SHA256(K_c, "calimero.cluster-identity.v1")` is `S` | **Done**: the leader sends the hybrid signature on assignments and bundles beside the Ed25519 one (`x-cluster-hybrid-signature`); a job node is started with the 3968-hex hybrid `--cluster-identity` (`identityHybrid` of `GET /ops/cluster`; the Ed25519 key alone is refused) and requires both; `purpose=orchestrator` quotes bind the hybrid key (`orchestrator.v2`) ([The hybrid cluster identity](https://calimero-network.github.io/core/protocol/compute-actions/#the-hybrid-cluster-identity)) |
| Bundles (`.mpk`) (done: `calimero-bundle`, node, meroctl, mero-js, app-registry) | publisher seed `S` | `signature.hybrid` beside the Ed25519 signature, label `calimero.bundle.manifest.v2\0`; signer id stays the Ed25519 `did:key`; required, both halves, on every release (below) |
| Org recovery key (done: node, `calimero-client`, mero-js, mero-py, mero-kotlin, mero-swift) | owner's seed `S` (unchanged 64 hex) | public half 1984 bytes; recovery signatures hybrid, label `calimero.org-recovery.v2\0`; an Ed25519 key and a v1 signature are refused (below) |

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
payload. A verifier requires `hybrid`, its algorithm,
`hybrid.publicKey[..32] == publicKey`, and both halves: a manifest without a
verified hybrid signature is refused at install (`403
HYBRID_SIGNATURE_REQUIRED` at the node, `403 hybrid_signature_required` at the
registry), whoever signed it, so stripping `hybrid` gains nothing and no
per-publisher pin is kept. `meroctl app sign`,
`app signer`, `app pack` (also `--dev`) and mero-js's `pack` sign hybrid. The
vector is `crates/bundle/tests/fixtures/hybrid-manifest-v1.json` (seed `07`×32).
`calimero-bundle` is published and so carries its own copy of the primitive,
checked against `crates/identity/tests/fixtures/hybrid-signature-v1.json`.

### Org recovery

```text
v2 message = "calimero.org-recovery.v2\0" || org || 0x00 || account || 0x00 || nonce
v2 signature = hybrid signature of the message (both halves sign it unhashed), base64url
```

The stored key is the hybrid one (1984 bytes) and the signature v2, both halves
verifying. An Ed25519 key (`SetRecoveryKey`, `CreateOrg`) and a v1 signature
(`"calimero.org-recovery.v1\0"`, Ed25519 alone) are refused `400
POST_QUANTUM_REQUIRED`. The vector is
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
made before it. An adversary who recorded traffic of a cluster before
1.0.0-rc.41, and who holds its host's disks, can later open with a quantum
computer:

| Recorded | Opens |
| --- | --- |
| A KMS release in `sealed-key/v1` or `v2` (and its TLS) | that release's K_r, and with it that cluster's K_c and every row, snapshot and backup |
| A cluster-key delivery over a classic sealed session (IK version `0x03`) | that cluster's K_c directly |
| A recovery file of format 1 (HPKE to an X25519 backup key) | that file's data key |
| A client's classic sealed session | that session's requests and answers |

None of it opens anything of a cluster on 1.0.0-rc.41 or later: such a cluster
is recreated, not rolled, so it mints its own K_c and every link that carries a
key is hybrid. Retire what an earlier cluster left: destroy its data disks, its
`--backup-dir`, its format-1 recovery files and the X25519 backup keys' private
halves.

## 7. Post-quantum only

Every node is post-quantum only from 1.0.0-rc.41; there is no setting (the
`merod --post-quantum-only` of earlier drafts is gone). Each classic form is
refused where the node first meets it, before anything is proposed to a log:

| Classic form | Refused |
| --- | --- |
| Sealed handshake `0x02`/`0x03` | `400 post_quantum_required`; the node's own peer, job-node and key-delivery channels are hybrid |
| X25519 backup key (`/ops`, `/orgs/{org}`, `/auth` `backup-key`) | `400 POST_QUANTUM_REQUIRED` |
| `.rbak` format 1 | never written; `400 BAD_RECOVERY_FILE` when offered back |
| Release without a hybrid signature, any signer | `403 HYBRID_SIGNATURE_REQUIRED` |
| Ed25519 recovery key, v1 recovery signature | `400 POST_QUANTUM_REQUIRED` |
| `v2` session token | never issued, never taken; a peer attested without a hybrid key is refused |
| `receipt-key.v3`, `orchestrator.v1` quotes | never answered; refused by every verifier |
| A mero-kms without `pq/v1` | no key fetched from it, whatever `kms.required_capabilities` says |
| The Ed25519 `--cluster-identity` of a job node | refused at start |

Apply refuses the same keys (`system::backup_key_fits`,
`system::recovery_key_of`), which is safe only because rc.41 replays no
earlier log. The opt-ins that chose between the forms are gone: the
`x-calimero-signatures` request header, the `hybrid=true` attestation query,
`GET /health`'s `postQuantumOnly`, the `x-calimero-pq` sealed header and the
cluster-version features that gated each hybrid form. Unchanged: TLS (section
5, which keeps its classic fallback for outside servers), passkeys and TDX
quotes. What each party does is
[1.0.0-rc.41: post-quantum only](https://calimero-network.github.io/core/operate/compatibility/#100-rc41-post-quantum-only).

## Costs

Measured in this repository (`cargo bench -p calimero-sealed`; primitives on
the same 4-vCPU host): ML-KEM-1024 encapsulation or decapsulation about 20 µs
(X25519 about 65 µs); a hybrid handshake 0.73 to 0.90 ms against 0.69 ms
classic, once per one-hour session; sealed requests unchanged. ML-DSA-65
signing about 170 µs, verification 50 to 75 µs (Ed25519 25 µs and 43 µs).
