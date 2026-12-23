# calimero-tee-attestation - TDX Quotes: Generate, Verify, Judge

Generates Intel TDX quotes on the TD, verifies quotes from peers against Intel's collateral, and judges a verified quote against a policy (TCB status, collateral baseline, measurements).
It is the attestation layer every other trust decision stands on: a client trusting a node, a node admitting a peer, a node trusting the KMS it takes its storage key from.

Spec: [TEE attestation](https://calimero-network.github.io/core/protocol/tee-attestation/), especially [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).

```bash
cargo test   -p calimero-tee-attestation                             # real path only
cargo test   -p calimero-tee-attestation --features mock-attestation  # + the mock path
cargo test   -p calimero-tee-attestation --features cli               # + the CLI's exit-code contract
cargo clippy -p calimero-tee-attestation --all-targets -- -D warnings                   # CI runs clippy in
cargo clippy -p calimero-tee-attestation --all-targets --all-features -- -D warnings    # both configurations
```

The tests are offline: a real production quote and its 2025 Intel collateral (`tests/fixtures/`, dcap-qvl's samples) and a local axum server standing in for the collateral source.

## The big picture

```mermaid
flowchart LR
    subgraph TD["attested TD (merod)"]
        RD["report data<br/>nonce ‖ binding"] --> GEN[generate_attestation]
        GEN -->|configfs TSM report| TDX[(TDX module)]
    end
    GEN -- quote bytes --> V
    subgraph Verifier["verifier (client, peer, merod checking its KMS)"]
        V[verify_attestation] --> COL[fetch collateral<br/>Intel PCS / PCCS]
        V --> VR[VerificationResult<br/>crypto · nonce · binding]
        VR --> P["policy_valid(&VerifierPolicy)<br/>TCB · baseline · measurements"]
        P --> OK{admit?}
    end
```

Three layers, each answering one question:

| Layer | Question | Function | Fails with |
| --- | --- | --- | --- |
| Generate | "Sign my report data" | `generate_attestation` | `AttestationError` |
| Verify | "Is this a fresh quote from a genuine, non-debug TD, bound to what I expect?" | `verify_attestation` (collateral fetched now), `verify_evidence` (collateral given, offline) | `AttestationError`, or `false` flags on `VerificationResult` |
| Judge | "Is it a platform and image I trust?" | `VerificationResult::policy_valid` | `PolicyRejection` |

**`is_valid()` is not an authorization.** It is true for a quote from a `Revoked` platform running any image at all.
Admit on `policy_valid`.
`is_valid` stays crypto-only because the KMS checks (`calimero-kms-client`'s `enforce_attestation_policy`, mero-kms's `get_key.rs`) build their own policies on it.

## Report data: what a quote commits to

```text
 report data (64 bytes)
 ┌──────────────────────────────┬──────────────────────────────────────────────┐
 │ 0..32   nonce                │ 32..64  binding                              │
 │ the verifier's challenge:    │ what the quote vouches for: an app hash,     │
 │ an old quote cannot replay   │ a signing key, or attest_transport_binding:  │
 │                              │ SHA-256(domain ‖ inner ‖ transport_key)      │
 └──────────────────────────────┴──────────────────────────────────────────────┘
```

- The binding is **mandatory** at verify time: `verify_attestation` and `verify_mock_attestation` take `expected_app_hash: &[u8; 32]`, never an `Option`. A quote that binds nothing authorizes nothing; do not add a "verify without binding" helper.
- `attest_transport_binding` binds the node's X25519 sealed-transport key, so a TLS-terminating proxy in front of a node cannot read what a client seals. `calimero-sealed`'s server and `calimero-client`'s `attest` both call it; mero-js repeats it against a fixed vector (`report_data/tests.rs`).

## Verifying a quote

```mermaid
sequenceDiagram
    autonumber
    participant C as caller
    participant V as verify.rs
    participant Q as quote.rs
    participant K as collateral.rs
    participant S as collateral source<br/>(Intel PCS or CALIMERO_TEE_COLLATERAL_URL)

    C->>V: verify_attestation(quote, nonce, app_hash)
    V->>Q: parse_tdx_quote (every length bounds-checked)
    V->>K: fetch_collateral
    K->>K: dry run with no network<br/>(certification data parses?)
    K->>S: PCK cert, CRLs, TCB info, QE identity
    S-->>K: collateral (last status + URL recorded)
    V->>K: refuse_expired_collateral (nextUpdate)
    V->>V: dcap_qvl::verify → signature, tcb_status
    V->>Q: is_debug_td (TDATTRIBUTES bit 0)
    V->>V: ReportDataCheck: nonce, binding
    V-->>C: VerificationResult { quote_verified, nonce_verified,<br/>application_hash_verified, tcb_status,<br/>tcb_evaluation_data_number, quote }
```

### A verdict or no verdict

A failure means one of two things, and callers must not confuse them: `calimero-client` maps "no verdict" to `VerifierUnavailable` (try later), and the CLI exits `2` rather than `0`.
An outage that reads as a rejection is noise; a rejection that reads as an outage is an open door.

| What happened | Error | Meaning |
| --- | --- | --- |
| Bytes are not a quote, too short, or a declared length overruns them | `QuoteParsingFailed` | verdict |
| Certification data does not parse (caught by the no-network dry run, before any request) | `QuoteParsingFailed` | verdict |
| Source answered **400 or 404** to the **PCK certificate** or **TCB info** request (they carry the node's PPID and FMSPC) | `QuoteVerificationFailed` | verdict |
| Signature chain does not verify, or a debug TD | `quote_verified: false` | verdict |
| Any other status (401, 403, 5xx, 408, 425, 429), any status on a CRL or QE identity request, a transport error | `CollateralFetchFailed` | no verdict |
| Collateral past its `nextUpdate`, or without a readable one | `CollateralFetchFailed` | no verdict |

The meaning is read from the **status and URL of the last response** (`RecordingHttp`), never from dcap-qvl's error text.

### The collateral source decides the TCB verdict

`tcb_status` is only meaningful against the TCB evaluation data (baseline) that produced it, and Intel publishes several at once (`update=early` ran ahead of `update=standard`: 22 vs 20 in August 2026).
dcap-qvl asks for none in particular, so a node takes the source's default.

- **`CALIMERO_TEE_COLLATERAL_URL`** names the source; unset or blank means Intel PCS. Pointing a fleet at one PCCS makes every node judge against the same baseline. Do **not** switch to dcap-qvl's `CollateralClient::from_env`: it falls back to Phala's PCCS and would silently move every node's source, and with it admission.
- **`tcb_evaluation_data_number`** on `VerificationResult` records which baseline decided `tcb_status`, and is logged with it.
- **Superseded collateral is refused**: Intel signs every baseline and never revokes one, so a source serving an old baseline passes signature checks. `refuse_expired_collateral` refuses collateral past its `nextUpdate`, and `policy_valid` refuses a baseline below `DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER` (20) or unknown. Its doc comment says when and how it is bumped (a `fix:` PR, in step with the SDK verifiers).
- **`policy_core ⊆ policy_kms`**: admission (this crate, dcap-qvl) and key release (mero-kms, Intel Trust Authority) judge a node with different code. Anything core admits, the KMS must serve, or a node joins its group and never gets a key.
- A PCCS changes one thing inside dcap-qvl: the root CA CRL is fetched from `rootcacrl` and hex-decoded. It falls back cleanly.
- The collateral client trusts bundled public roots (reqwest `rustls-tls`), so a PCCS behind a private CA fails as an outage.

### Offline: `verify_evidence`

`verify_evidence(quote, collateral, attested_at, bound_key_hash)` is the same check as a pure function: collateral passed in, judged at a given time, no network.
Every node replaying it reaches the same verdict, where `verify_attestation` would drift as collateral expires.
A real quote without collateral is refused. Today its only caller is the `quote_parse` fuzz target (`fuzz/`), with `quote_report_data` (a structural read of the 64 bytes, verifying nothing); retarget that target before removing them.

## Judging a quote: `policy_valid`

`VerificationResult::policy_valid(&VerifierPolicy)` returns the first rejection, in this order:

```mermaid
flowchart TD
    A[quote_verified && nonce_verified] -->|no| R1[NotCryptoValid]
    A --> B{require_app_hash &&<br/>binding failed}
    B -->|yes| R2[AppHashNotBound]
    B --> C[is_valid]
    C -->|no| R1
    C --> D{tcb_status}
    D -->|Revoked, any case| R3[TcbRevoked]
    D -->|Mock| M{accept_mock}
    M -->|no| R4[MockNotAccepted]
    M -->|yes| G
    D -->|other| E{in allowlist?<br/>empty = UpToDate only}
    E -->|no| R5[TcbNotAllowed]
    E -->|yes| F{baseline ≥ floor?<br/>unknown = no}
    F -->|no| R6[TcbEvaluationDataTooOld]
    F -->|yes| G{allowed_mrtd empty<br/>and no allowed_firmware?}
    G -->|yes| R7[EmptyMrtdAllowlist]
    G --> H{RTMR1-3 allowlists empty?}
    H -->|yes| R8[EmptyImageAllowlist]
    H --> I{every register in its allowlist?<br/>RTMR0 only when pinned;<br/>with allowed_firmware: MRTD and RTMR0 are one pair}
    I -->|no| R9[MeasurementMismatch]
    I -->|yes| OK[Ok]
```

`VerifierPolicy` fails closed everywhere except RTMR0:

| Field | Empty / default means |
| --- | --- |
| `allowed_tcb_statuses` | only `UpToDate` (`DEFAULT_ALLOWED_TCB_STATUS`), never "skip" |
| `allowed_mrtd` | reject (unless `allowed_firmware` is set): MRTD measures the firmware, which every image on a cloud shares |
| `allowed_firmware` | empty: the two lists above and below apply. Non-empty: replaces `allowed_mrtd` and `allowed_rtmr0`, and the quote's MRTD and RTMR0 must be one listed `(mrtd, rtmr0)` pair, so two firmware rollouts are never mixed |
| `allowed_rtmr1`, `allowed_rtmr2`, `allowed_rtmr3` | reject: these name the image (kernel, command line with the rootfs hash, runtime role) |
| `allowed_rtmr0` | not compared: it measures the virtual hardware, not the image |
| `accept_mock` | `false` |
| `require_app_hash` | `true`. Not a bypass: clearing it changes which rejection is reported, never the verdict |
| `min_tcb_evaluation_data_number` | `DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`; a policy can raise the floor, never lower it |

`TCB_STATUS_MOCK`, `TCB_STATUS_REVOKED` and `accept_mock` are **not** feature-gated: `policy_valid` only compares strings, and a release build must still be able to refuse a mock quote.

## The mock path (`mock-attestation`, default off)

A mock quote is `MOCK_TDX_QUOTE_V1 ‖ report_data[64] ‖ zeros` (256 bytes): it exercises the protocol on machines without TDX and proves nothing.

| | Without the feature (every release) | With it (dev, CI, the mock harness) |
| --- | --- | --- |
| `generate_mock_attestation`, `is_mock_quote`, `verify_mock_attestation` | do not exist | exported from `src/mock.rs` |
| `generate_attestation` off Linux | `QuoteGenerationFailed` | a mock quote, `is_mock: true`, with a `warn!` |
| A mock quote handed to `verify_attestation` | fails to parse | fails to parse (only `verify_mock_attestation` reads it) |
| `verify_evidence`, `quote_report_data` on a mock quote | fail to parse | read it, `is_mock: true` |

- **`verify_mock_attestation`** reports `quote_verified: true` (no signature to check), `tcb_status: "Mock"`, no baseline, and a placeholder `Quote` whose measurements are all zero; only `reportdata` is real.
- **`is_mock_quote` is a routing signal, not a security boundary**: anyone can write the header. Whether a mock quote is acceptable is the caller's policy (`accept_mock`; `calimero-kms-client` also needs its own `mock-attestation` feature and `MEROD_ALLOW_MOCK_KMS_ATTESTATION`).
- **Every caller of `generate_attestation` checks `is_mock`**: with the feature on, a non-Linux build returns a mock quote instead of failing.
- `.github/workflows/release.yml` fails a release whose `merod` resolves the feature. Consumers enable it explicitly (`calimero-tee-attestation/mock-attestation`); none lists it by default.
- A mock symbol is referenced only under `#[cfg(feature = "mock-attestation")]`, and the crate stays clippy-clean in both configurations.

## `calimero-tee-verify` (`cli` feature, default off)

A JSON-in, JSON-out wrapper over `verify_attestation` for verifiers that are not Rust: mdma's manager (Python) verifies the quotes fleet nodes submit at registration.
The feature exists so a default build pulls no async runtime (`cli = ["dep:tokio"]`, `required-features = ["cli"]`).

```text
stdin:  {"quote_b64" | "quote_hex": "...", "nonce_hex": "<64 hex>", "app_hash_hex": "<64 hex>"}
stdout: {"valid": true, "quote_verified": true, "nonce_verified": true,
         "application_hash_verified": true, "tcb_status": "UpToDate", "advisory_ids": [],
         "tcb_evaluation_data_number": 20,
         "measurements": {"mrtd": "...", "rtmr0": "...", "rtmr1": "...", "rtmr2": "...", "rtmr3": "..."}}
```

| Exit | Meaning |
| --- | --- |
| `0` | A verdict. Read `valid`; it may be `false`. |
| `1` | Unusable input (bad JSON, hex, or lengths). |
| `2` | **No verdict** (unparseable quote, collateral unavailable). Fail closed; never "invalid, carry on". |

- `valid` is `is_valid()`: TCB status, baseline and measurements are reported for the caller to enforce. A `Revoked` platform still reads `valid: true`.
- There is no mock path in the binary under any feature: a mock quote fails to parse and exits non-zero.
- Errors go to stdout as JSON too, because the caller is a program. `tests/verify_cli.rs` pins the exit codes.

## Module map

```mermaid
flowchart TD
    lib["lib.rs<br/>re-exports"]
    lib --> generate["generate.rs<br/>generate_attestation"]
    lib --> verify["verify.rs<br/>VerificationResult, verify_attestation"]
    lib --> evidence["evidence.rs<br/>verify_evidence, quote_report_data"]
    lib --> policy["policy.rs<br/>policy_valid, VerifierPolicy"]
    lib --> mock["mock.rs<br/>(mock-attestation)"]
    lib --> kms["kms_evidence.rs<br/>KmsEvidence"]
    verify --> collateral["collateral.rs<br/>source, fetch, expiry, baseline"]
    verify --> quote["quote.rs<br/>Quote, parse, debug TD"]
    verify --> rd["report_data.rs<br/>binding, nonce/hash check"]
    evidence --> quote
    mock --> rd
    generate --> quote
```

| File | What it holds |
| --- | --- |
| `src/lib.rs` | Crate docs and the public API |
| `src/quote.rs` | `Quote` and its parts (a wire format, unchanged since v1's `admin::Quote`), `parse_tdx_quote`, `is_debug_td` |
| `src/quote/raw.rs` | The quote's byte layout (v4, v5; TD 1.0 and 1.5 bodies), bounds-checked |
| `src/generate/tsm.rs` | The kernel's configfs TSM report interface (`/sys/kernel/config/tsm/report`) |
| `src/report_data.rs` | `attest_transport_binding`, `ReportDataCheck` (the nonce and binding comparison both verifiers use) |
| `src/generate.rs` | `generate_attestation` (Linux; non-Linux with and without `mock-attestation`), `AttestationResult` |
| `src/collateral.rs` | The collateral source, the fetch and how its failures are typed, `refuse_expired_collateral`, `tcb_evaluation_data_number_of` |
| `src/verify.rs` | `VerificationResult`, `is_valid`, `verify_attestation` |
| `src/evidence.rs` | `verify_evidence`, `EvidenceVerdict`, `quote_report_data` |
| `src/policy.rs` | `policy_valid`, `VerifierPolicy`, `PolicyRejection`, `MeasurementRegister`, the TCB constants |
| `src/mock.rs` | The mock path (`mock-attestation` only) |
| `src/kms_evidence.rs` | `KmsEvidence`: the KMS quote a node accepted, reported at `GET /attestation?purpose=kms` |
| `src/error.rs` | `AttestationError` |
| `src/bin/verify_cli.rs` | `calimero-tee-verify` (`cli` only) |
| `src/test_support.rs` | The fixture quote and collateral the unit tests share |

Each module's unit tests live in `src/<module>/tests.rs`; `tests/verify_cli.rs` is the CLI's integration test.

## Consumers

| Crate | Uses |
| --- | --- |
| `calimero-node` (`attest.rs`, `kms.rs`) | `generate_attestation`, `KmsEvidence` |
| `calimero-sealed` | `attest_transport_binding` |
| `calimero-client` (`attest.rs`) | `verify_attestation`, `policy_valid`, `VerifierPolicy`, `QuoteBody`, `AttestationError::CollateralFetchFailed`; `generate_mock_attestation` in tests |
| `calimero-kms-client` | `generate_attestation`, `verify_attestation`, `is_valid`, `KmsEvidence`, `is_mock_quote` / `verify_mock_attestation` (under its `mock-attestation`) |
| `fuzz/` (`quote_parse`) | `verify_evidence`, `quote_report_data` |
| mero-tee (KMS, gates; external, at a pinned rev) | `Quote` and its parts, `verify_attestation`, `is_valid` |

## Gotchas

- **A debug TD is never crypto-valid.** `TDATTRIBUTES.DEBUG` leaves the measurements unchanged while the host can read the TD's memory, so no allowlist catches it. The check is folded into `quote_verified`, which every caller builds on; do not move it into `policy_valid` alone, or the `is_valid` callers lose it.
- **Quote bytes are untrusted input.** Everything reads them through `parse_tdx_quote` (`src/quote/raw.rs`, our own reader of Intel's v4/v5 layout), which bounds-checks every declared length and refuses a non-TDX or non-P-256 quote; the `quote_parse` fuzz target drives it.
- **No AGPL code.** Quotes are parsed by `src/quote/raw.rs` and generated through configfs by `src/generate/tsm.rs`; both replace AGPL-3.0 crates (`tdx-quote`, `configfs-tsm`). `tests/fixtures/tdx_quote.json` is the old parser's output for the fixture quote and pins `Quote`'s JSON byte for byte.
- **`AttestationError` carries strings**, not upstream errors: match on the variant, never on text or a downcast.
- **`Quote`'s JSON is a wire format** read by mero-kms and mero-tee: changing a field name or shape changes them too.
- **This crate is in `TRUST_BOUNDARY_PATHS`** ([`scripts/check-trust-boundary.py`](../../scripts/check-trust-boundary.py)); a PR touching it answers the PR template's Trust boundary block.

Part of [crates/](../AGENTS.md).
