# calimero-tee-attestation - TEE Attestation Generation and Verification

Generates and verifies Intel TDX attestation quotes, binding them to a nonce and an application/identity hash, with a mock path for non-Linux development.

## Package Identity

- **Crate**: `calimero-tee-attestation`
- **Entry**: `src/lib.rs`; the serializable `Quote`/`QuoteHeader`/`QuoteBody`/`CertificationData` types are this crate's own (`src/quote.rs`)
- **Key deps**: `tdx-quote` (parses raw TDX quote bytes), `dcap-qvl` (Intel DCAP collateral fetch + cryptographic quote verification), `reqwest` (the collateral transport, which records the last status and URL), `base64`/`hex` (encoding), `sha2` (`attest_transport_binding`, `KmsEvidence`), `serde`/`serde_json`, `tracing`. Linux-only: `configfs-tsm` (real quote generation via the kernel TSM configfs interface)

## Commands

```bash
# Build
cargo build -p calimero-tee-attestation

# Test (unit tests in `generate`, `evidence`, `verify`, `policy` and
# `kms_evidence`; the CLI's exit-code contract — see the `cli` feature below)
cargo test -p calimero-tee-attestation
```

### The `mock-attestation` feature (default OFF)

One of the crate's two features (the other is [`cli`](#the-cli-feature-and-calimero-tee-verify-default-off)). **`mock-attestation`** defaults **off**. It gates the entire mock path so it is *structurally absent* from production builds rather than merely runtime-guarded:

| Item | Without the feature |
| --- | --- |
| `MOCK_QUOTE_HEADER`, `generate_mock_attestation`, `is_mock_quote`, `create_mock_quote`, `verify_mock_attestation` | **Do not exist** (not compiled, not re-exported) |
| Non-Linux `generate_attestation` | Returns `AttestationError::QuoteGenerationFailed("mock attestation not compiled in; build with --features mock-attestation on non-TDX platforms")` instead of falling back to a mock quote |
| A `MOCK_TDX_QUOTE_V1` blob | Has no special handling: it just fails real DCAP parse and is rejected |

Platform selection is otherwise still `cfg(target_os = "linux")` vs not - real TDX quote generation only compiles on Linux. Callers own the policy decision (`mock_tee` / `accept_mock`) of whether a mock quote is acceptable; those policy *fields* remain regardless of the feature (they become inert when there is no mock code).

```bash
# Build/test the mock path (dev/CI/harness only)
cargo build -p calimero-tee-attestation --features mock-attestation
cargo test -p calimero-tee-attestation --features mock-attestation
```

Consumers propagate it explicitly to `calimero-tee-attestation/mock-attestation`. **No shipped crate lists it in default features**, and `.github/workflows/release.yml` fails the release if `cargo tree -e features -i calimero-tee-attestation -p merod` resolves it.

> **External consumers (mero-tee):** enabling `mock-attestation` re-exposes `is_mock_quote` / `verify_mock_attestation`. A consumer that calls those symbols must enable the feature explicitly; with it off they will not resolve.

### The `cli` feature and `calimero-tee-verify` (default OFF)

`verify_attestation` is a library function, so a verifier that is not written in Rust cannot reach it. **`cli`** builds `calimero-tee-verify`, a thin JSON-in/JSON-out wrapper over it, for exactly that caller — mdma's manager is Python and verifies quotes that fleet nodes submit to `POST /api/fleet/nodes/register`.

```bash
cargo build -p calimero-tee-attestation --features cli     # produces the binary
cargo test  -p calimero-tee-attestation --features cli     # includes tests/verify_cli.rs
```

The feature exists because `verify_attestation` is `async` while the library itself needs no runtime: `cli = ["dep:tokio"]`, and the `[[bin]]` carries `required-features = ["cli"]`. A default build therefore pulls no async runtime and produces no binary — `cargo build -p calimero-tee-attestation --bins` reports "no targets matched".

Reads one JSON object on stdin, writes one on stdout:

```text
{"quote_b64": "...", "nonce_hex": "<64 hex>", "app_hash_hex": "<64 hex>"}
  -> {"valid": true, "quote_verified": true, "nonce_verified": true,
      "application_hash_verified": true, "tcb_status": "UpToDate",
      "advisory_ids": [], "tcb_evaluation_data_number": 17,
      "measurements": {"mrtd": "...", "rtmr0": "...", "rtmr1": "...",
                       "rtmr2": "...", "rtmr3": "..."}}
```

`quote_hex` is accepted in place of `quote_b64`. Errors are written to stdout as JSON as well as to stderr, because the caller is a program.

**The exit code is the contract, and it separates "no" from "don't know."** Collateral is fetched from Intel PCS over the network, so a verdict and an outage must not look alike — otherwise an outage becomes an open door:

| Exit | Meaning |
| --- | --- |
| `0` | A verdict was reached. Read `valid`; it may be `false`. |
| `1` | The input was unusable (bad JSON, bad hex, wrong lengths). |
| `2` | **No verdict** could be reached (quote unparseable, collateral fetch failed). Not a rejection — fail closed, never treat as invalid-and-move-on. |

`tests/verify_cli.rs` pins that contract, which is the part a caller depends on and the part reading the JSON cannot check.

Two properties carry over from the library and matter more here, because the consumer is remote:

- **`valid` mirrors `is_valid()`, so it is crypto/structural only** — it ignores `tcb_status`, `tcb_evaluation_data_number` (hold it to `DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`) and the measurement registers, all *reported* for the caller to enforce. Collateral past its `nextUpdate` is refused before a verdict (exit `2`). A `Revoked` platform still produces `valid: true`. A caller that admits on `valid` alone has built the same trap `policy_valid` exists to avoid.
- **There is no mock path in this binary at all**, under any feature combination: it only ever calls `verify_attestation`, so a mock quote fails the real DCAP parse and exits non-zero rather than producing a verdict. That is deliberate — a mock quote is valid by construction, so accepting one would let an untrusted caller present something that verifies with no hardware behind it.

## Public API

| Item | Kind | Purpose |
| --- | --- | --- |
| `attest_transport_binding(inner, transport_key)` | fn | `SHA-256("calimero.tee-attest.transport-key.v1" \|\| inner \|\| transport_key)`: the second half of report data that commits a quote to the node's X25519 sealed-transport key. `calimero-sealed`'s server and `calimero-client`'s `attest` both call it |
| `generate_attestation(report_data)` | fn | Linux+TDX: calls `configfs_tsm::create_tdx_quote`, parses with `tdx_quote::Quote`, converts to `Quote`. Non-Linux: falls back to `generate_mock_attestation` with a `warn!` **only under `mock-attestation`**; without the feature it returns `QuoteGenerationFailed` |
| `generate_mock_attestation(report_data)` | fn | **`mock-attestation` only.** Builds a syntactically valid but cryptographically invalid quote on any platform; `is_mock: true` |
| `is_mock_quote(quote_bytes)` | fn | **`mock-attestation` only.** Checks for the `MOCK_QUOTE_HEADER` magic prefix |
| `AttestationResult` | struct | `quote_bytes: Vec<u8>`, `quote_b64: String`, `quote: Quote`, `is_mock: bool` |
| `verify_attestation(quote_bytes, nonce, expected_app_hash)` | async fn | Real path: parses the quote, fetches Intel PCS collateral (`dcap_qvl::collateral::get_collateral_from_pcs`), refuses collateral past its `nextUpdate` (`CollateralFetchFailed`), runs `dcap_qvl::verify::verify`, checks nonce and app hash against `report_input_data()` |
| `verify_mock_attestation(quote_bytes, nonce, expected_app_hash)` | fn | **`mock-attestation` only.** Verifies a mock quote's embedded nonce/app hash; `quote_verified` is unconditionally `true` (there is no signature) |
| `VerificationResult` | struct | `quote_verified`, `nonce_verified`, `application_hash_verified: bool`; `tcb_status: Option<String>`; `advisory_ids: Vec<String>`; `quote: Quote` |
| `VerificationResult::is_valid()` | fn | `quote_verified && nonce_verified && application_hash_verified`. **Crypto-only — not an authorization verdict**: it ignores `tcb_status` and the measurement registers, so it returns `true` for a crypto-valid quote from an `OutOfDate`/`Revoked` platform or an unapproved workload. Never admit/release a key on this alone |
| `VerificationResult::policy_valid(&policy)` | fn | The safe-by-construction gate new callers should use: folds `is_valid()` together with a fail-closed TCB allowlist, the mock decision, the MRTD/RTMR allowlists and the app-hash binding. `Result<(), PolicyRejection>` |
| `VerifierPolicy` | struct | The policy `policy_valid` enforces: `allowed_tcb_statuses`, `allowed_mrtd`, `allowed_rtmr0..3`, `accept_mock`, `require_app_hash`, `min_tcb_evaluation_data_number`. `VerifierPolicy::new(allowed_mrtd)` is the intended entry point. Every field fails closed (empty `allowed_mrtd` rejects; empty `allowed_tcb_statuses` enforces `DEFAULT_ALLOWED_TCB_STATUS`) — except `allowed_rtmr0..3`, where empty deliberately skips that register |
| `PolicyRejection` | enum | Typed reason: `NotCryptoValid`, `TcbRevoked`, `TcbNotAllowed { status }`, `MockNotAccepted`, `EmptyMrtdAllowlist`, `MeasurementMismatch { register }`, `AppHashNotBound`, `TcbEvaluationDataTooOld { number, floor }` |
| `MeasurementRegister` | enum | `Mrtd`, `Rtmr0..3` — names the register in `MeasurementMismatch` |
| `DEFAULT_ALLOWED_TCB_STATUS` / `TCB_STATUS_REVOKED` / `TCB_STATUS_MOCK` | const | `"UpToDate"` / `"Revoked"` / `"Mock"`. **Not** gated by `mock-attestation`: `policy_valid` only compares the `tcb_status` *string*, so production builds must keep the ability to reject a mock quote |
| `DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER` | const | The floor on Intel's `tcbEvaluationDataNumber` a real quote's `tcb_status` may be computed against (20). `policy_valid` enforces the higher of it and the policy's `min_tcb_evaluation_data_number`, and refuses an unknown number; `calimero-kms-client` holds the KMS's quote to it. Its doc comment says when and how it is bumped |
| `verify_evidence(quote_bytes, collateral, attested_at, bound_key_hash)` / `EvidenceVerdict` | fn / struct | Offline check: DCAP against collateral passed in (`QuoteCollateralV3`, re-exported) at a given time, plus the debug-TD check and the binding in report data bytes `32..64`. No network; a real quote without collateral is refused. Mock quotes only under `mock-attestation` |
| `quote_report_data(quote_bytes)` | fn | The 64 report data bytes a quote carries, read **without verifying anything** (mock quotes under `mock-attestation`) |
| `KmsEvidence` | struct | What a TD saw of the mero-kms replica it took a key from (host, release, profile, registers, TCB status, quote hash, time): recorded by `calimero-kms-client`, reported by the node at `GET /attestation?purpose=kms` (`kms_evidence.rs`) |
| `AttestationError` | enum | `NotSupported`, `QuoteGenerationFailed`, `QuoteParsingFailed`, `QuoteConversionFailed`, `QuoteVerificationFailed`, `CollateralFetchFailed`, `InvalidNonce`, `InvalidApplicationHash`, `NonceMismatch { expected, actual }`, `ApplicationHashMismatch { expected, actual }`, `SystemTimeError` - all carry `String` context, no source-error chaining |

`Quote`/`QuoteHeader`/`QuoteBody`/`CertificationData`/`QeReportCertificationDataInfo` are defined here (`quote.rs`) with `Quote: TryFrom<tdx_quote::Quote>`; mero-kms and the gates in mero-tee import them from `calimero_tee_attestation` once they move past core rev 23cf02c.

### Consumers in this workspace

`calimero-node` (`attest.rs`, `kms.rs`: `generate_attestation`, the mock pair, `KmsEvidence`), `calimero-sealed` (`attest_transport_binding`), `calimero-client` (`attest.rs`: `verify_attestation`, `policy_valid`, `VerifierPolicy`), `calimero-kms-client` (`generate_attestation`, `verify_attestation`, `is_valid`, `KmsEvidence`).

### Used only by the fuzz target

`verify_evidence`, `EvidenceVerdict`, `quote_report_data` and the `QuoteCollateralV3` re-export (`evidence.rs`) are called by nothing in the workspace's crates, mero-tee or the apps; the `quote_parse` fuzz target (`fuzz/`) drives them on arbitrary bytes. They are kept for it: removing them means retargeting that fuzz target first.

`PolicyRejection`, `MeasurementRegister` and the TCB constants are used only through `policy_valid`.

## Mental Model: Generate vs Verify

Generation and verification are asymmetric and live in separate modules for a reason: generation only runs on the machine being attested (needs the TDX hardware path), verification runs on whichever peer is checking someone else's claim (needs only network access to Intel PCS, no TDX hardware).

**Generate** (`src/generate.rs`): report data (`nonce || app_hash`, 64 bytes) goes in, a `Quote` comes out. On Linux this is a real hardware call through `configfs-tsm` into the TDX module; the returned raw bytes are re-parsed with `tdx_quote::Quote::from_bytes` purely to convert them into the serializable `Quote` struct for transport/storage. Off Linux, `generate_attestation` silently degrades to `generate_mock_attestation` - same function signature, different guarantees, so callers must always check `result.is_mock` before trusting anything.

**Verify** (`src/verify.rs`): a `Quote`'s raw bytes go in, a `VerificationResult` comes out. Three independent checks compose into `is_valid()`:
1. `quote_verified` - cryptographic: DCAP verify() against collateral fetched from Intel's PCS, using current wall-clock time for freshness, **and** the TD is not a debug TD (`TDATTRIBUTES.DEBUG`, bit 0).
2. `nonce_verified` - `report_data[0..32] == nonce`, defeats replay of an old quote.
3. `application_hash_verified` - `report_data[32..64] == expected_app_hash`. This argument is **mandatory** (not `Option`) by design: an attestation that doesn't bind to a specific application/identity is meaningless as an authorization artifact, so there is no "skip the binding check" code path.

Mock quotes (`is_mock_quote`, magic header `MOCK_QUOTE_HEADER = b"MOCK_TDX_QUOTE_V1"`) exist purely so the generate/verify protocol flow can be exercised on non-TDX dev machines and in CI. `verify_mock_attestation` unconditionally sets `quote_verified = true` since there is no real signature to check - it only re-checks nonce and app hash. Never call it on a quote you haven't already confirmed with `is_mock_quote`; it errors out if the header doesn't match, but the caller is still responsible for deciding whether mock quotes are policy-acceptable at all (see below).

## Relationship to the KMS

This crate has no KMS-specific code - it is a generic TDX quote generate/verify library. The KMS is mero-kms running as a GCP TDX cluster, and its client lives in `crates/kms-client` (`calimero-kms-client`): `merod` calls `generate_attestation` to produce its own quote when requesting a key, and calls `verify_attestation` / `verify_mock_attestation` to check the quote the KMS returns from `/attest` before trusting a fetched storage encryption key. Pinning that quote's MRTD and RTMR0-3 to the release policy, and the mock/real decision (reject a mock quote unless explicitly allowed: in `calimero-kms-client`, only with its `mock-attestation` feature and `MEROD_ALLOW_MOCK_KMS_ATTESTATION`), are entirely the caller's responsibility - this crate just answers "is this quote's binding and signature valid," it never decides whether mock is acceptable.

## Key Files

| Path | What's there |
| --- | --- |
| `src/lib.rs` | Public re-exports and module-level docs; the module boundary is intentional (generate/verify/evidence/error are independently testable and have different platform `cfg`s) |
| `src/generate.rs` | `generate_attestation`, `generate_mock_attestation`, `is_mock_quote`, `create_mock_quote`, `MOCK_QUOTE_HEADER`, `AttestationResult`, `attest_transport_binding` |
| `src/kms_evidence.rs` | `KmsEvidence` |
| `src/evidence.rs` | `verify_evidence`, `EvidenceVerdict`, `quote_report_data` (the fuzz target's entry points, above) |
| `src/verify.rs` | `verify_attestation`, `verify_mock_attestation`, `VerificationResult` |
| `src/policy.rs` | `VerificationResult::policy_valid`, `VerifierPolicy`, `PolicyRejection`, `MeasurementRegister`, the TCB constants, and the policy unit tests. The TCB rules are the contract a node's admission and mero-kms's key release must agree on (`policy_core ⊆ policy_kms`, see `verify.rs`) |
| `src/error.rs` | `AttestationError` |
| `src/bin/verify_cli.rs` | **`cli` feature only.** `calimero-tee-verify`: stdin/stdout JSON over `verify_attestation`, for verifiers that are not Rust. Module docs carry the full interface and the exit-code contract |
| `tests/verify_cli.rs` | Pins that exit-code contract: unusable input exits 1, an unjudgeable quote exits 2 rather than reporting invalid, and a mock quote never produces a verdict |

## Invariants and Gotchas

- **A debug TD is never crypto-valid**: `TDATTRIBUTES.DEBUG` leaves MRTD and RTMRs unchanged but lets the host read the TD's memory, so no measurement allowlist can catch it. `verify_attestation` folds the check into `quote_verified`, which is what every caller builds on. Do not move it into `policy_valid` alone: the enforcement layers that use `is_valid()` directly (`calimero-kms-client`'s KMS check, mero-kms) would lose it.
- **App hash binding is not optional at verify time**: both `verify_attestation` and `verify_mock_attestation` take `expected_app_hash: &[u8; 32]` as a required argument, never `Option`. If you're tempted to add a "verify without app hash" convenience function, don't - that would let an attestation for one application be replayed to authorize a different one.
- **`is_mock` must be checked by every caller of `generate_attestation`**: *under the `mock-attestation` feature* the function silently returns a mock result on non-Linux instead of erroring, so code that assumes "if this returned Ok, it's a real TDX quote" is wrong on any non-Linux build with that feature on (dev laptops, the mock harness). Without the feature (the default, and every release build) the non-Linux body errors instead, so `is_mock` can never be `true` there - but keep the check: it is what makes the caller correct in both configurations.
- **Mock quotes are format-tagged, not crypto-tagged**: `is_mock_quote` only checks for a 17-byte magic prefix (`MOCK_TDX_QUOTE_V1`). There is no signature distinguishing a mock from a real quote beyond this header - do not rely on it as a security boundary, only as a routing signal for which verify function to call.
- **A failed collateral fetch is typed by the last response status, never by error text**: `verify_attestation` dry-runs `fetch` with no network first (a failure before any request is `QuoteParsingFailed`), then a 400 or 404 on the PCK certificate or TCB info request (the two carrying values the node chose) is `QuoteVerificationFailed`, anything else (401/403, any status on a CRL or QE identity, transport errors) `CollateralFetchFailed`.
- **The collateral client trusts bundled public roots**: `calimero-utils-tls` (the Mozilla roots, `X25519MLKEM768` offered first), unlike dcap-qvl's OS-store client, so a PCCS behind a private CA fails as an outage (`CollateralFetchFailed`).
- **`verify_attestation` requires network access**: it fetches collateral on every call; there is no local/cached collateral path in this crate. A verifier with no network route to the collateral endpoint cannot verify real quotes.
- **The collateral endpoint is configurable, and it decides the TCB verdict**: `CALIMERO_TEE_COLLATERAL_URL` overrides it; unset (or blank) means Intel PCS, which is what this crate has always used. This is not cosmetic — `tcb_status` is only meaningful against the TCB evaluation data that produced it, dcap-qvl 0.5.3 sends no `update` parameter on the TCB request, and Intel publishes several baselines concurrently. Pointing a fleet at one PCCS is the supported way to make every node evaluate against the *same* collateral; the resulting `tcb_evaluation_data_number` on `VerificationResult` records which. Because any source can be named, the collateral is not trusted for being Intel-signed alone: `verify_attestation` refuses collateral past its `nextUpdate`, and `policy_valid` refuses a verdict computed against evaluation data below `DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`, so a source serving an older baseline cannot make an out-of-date platform read `UpToDate`. Note a PCCS also changes one thing inside dcap-qvl: the root CA CRL is fetched from `rootcacrl` and hex-decoded rather than read as binary DER (it falls back cleanly). Do **not** switch to dcap-qvl's `CollateralClient::from_env` to get this — it reads the same class of setting but defaults to Phala's PCCS, which would silently redirect every node's collateral source and therefore its admission decisions.
- **`AttestationError` variants carry only `String`, not `Box<dyn Error>`**: underlying errors from `dcap_qvl`, `tdx_quote`, `configfs_tsm`, etc. are stringified with `{err:?}` at the call site and lose their original type; don't try to `downcast` an `AttestationError` to find a specific upstream failure.
- **`create_mock_quote` produces all-zero measurements**: `mrtd`, `mrseam`, RTMRs, etc. are all `"00..00"` hex strings, not derived from anything - a mock quote's measurement fields carry no information, only `reportdata` (the actual nonce/app_hash) is real.
- **A Linux-only dep gates real generation**: `configfs-tsm` is only pulled in `cfg(target_os = "linux")`; `generate_attestation` has an entirely separate non-Linux body. The non-Linux `generate_attestation` splits again on `mock-attestation`: mock fallback with the feature, hard `QuoteGenerationFailed` without it.
- **Do not reintroduce an ungated reference to a mock symbol**: `is_mock_quote` / `verify_mock_attestation` / `generate_mock_attestation` / `MOCK_QUOTE_HEADER` only exist under `mock-attestation`. Every call site must sit under `#[cfg(feature = "mock-attestation")]` with a real-only counterpart under `#[cfg(not(...))]`, and the crate must stay clippy-clean in **both** configurations (that is the CI gate).

Part of [crates/](../AGENTS.md).
