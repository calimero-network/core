//! TDX quote verification.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::quote::Quote;
use dcap_qvl::collateral::{CollateralClient, INTEL_PCS_URL};
use dcap_qvl::configs::DefaultConfig;
use dcap_qvl::http::{HttpClient, HttpResponse};
use dcap_qvl::tcb_info::TcbInfo as DcapTcbInfo;
use dcap_qvl::verify::verify;
use dcap_qvl::QuoteCollateralV3;
use serde::Deserialize;
use tdx_quote::Quote as TdxQuote;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tracing::{error, info, warn};

use crate::error::AttestationError;
#[cfg(feature = "mock-attestation")]
use crate::generate::{is_mock_quote, MOCK_QUOTE_HEADER};

const COLLATERAL_TIMEOUT: Duration = Duration::from_secs(180); // dcap-qvl's own default
const PCK_CERT_SEGMENT: &str = "pckcert"; // carries the node's PPID
const TCB_INFO_SEGMENT: &str = "tcb"; // carries the node's FMSPC

/// Parse a TDX quote from bytes a peer chose.
///
/// The parser slices past a short input once its header parses, so a quote too
/// short for its version's body is refused before it, and a panic is refused
/// as a parse failure.
pub(crate) fn parse_tdx_quote(quote_bytes: &[u8]) -> Result<TdxQuote, AttestationError> {
    const HEADER_LEN: usize = 48;
    let body_len = match quote_bytes
        .get(..2)
        .map(|v| u16::from_le_bytes([v[0], v[1]]))
    {
        Some(4) => 584,
        Some(5) => 648,
        _ => 0,
    };
    if quote_bytes.len() < HEADER_LEN + body_len || quote_bytes.len() < HEADER_LEN {
        return Err(AttestationError::QuoteParsingFailed(
            "quote is too short".to_owned(),
        ));
    }
    std::panic::catch_unwind(|| TdxQuote::from_bytes(quote_bytes))
        .map_err(|_| AttestationError::QuoteParsingFailed("quote parser panicked".to_owned()))?
        .map_err(|err| AttestationError::QuoteParsingFailed(format!("{err:?}")))
}

/// Result of verifying a TEE attestation.
///
/// This is a *report* of the crypto/structural checks the verifier performed
/// plus the raw material a caller needs to make a policy decision. It is NOT an
/// authorization verdict on its own. In particular, `tcb_status`, `advisory_ids`
/// and the measurement registers in `quote.body` (`mrtd` / `rtmr0..3` /
/// `mrsignerseam`) are surfaced here precisely *because* the caller — not this crate
/// — is expected to enforce a policy over them. See [`Self::is_valid`].
#[derive(Debug, Clone)]
pub struct VerificationResult {
    /// Whether the quote's cryptographic signature is valid and the TD is not a
    /// debug TD.
    ///
    /// A debug TD (`TDATTRIBUTES.DEBUG`) reports the same measurements as the
    /// production TD it was launched from, but its host can read and write its
    /// memory. No measurement allowlist can tell the two apart, so the check
    /// lives here, where every caller inherits it through [`Self::is_valid`].
    pub quote_verified: bool,
    /// Whether the nonce in the report data matches the expected value.
    pub nonce_verified: bool,
    /// Whether the application hash matches the expected (mandatory) value.
    pub application_hash_verified: bool,
    /// TCB status reported by DCAP verification (for policy decisions).
    ///
    /// NOT consulted by [`Self::is_valid`]. A crypto-valid quote from an
    /// `OutOfDate`, `SWHardeningNeeded`, or `Revoked` platform still reports
    /// `quote_verified == true`; the caller must gate on this field.
    pub tcb_status: Option<String>,
    /// Advisory IDs reported by DCAP verification.
    ///
    /// NOT consulted by [`Self::is_valid`]; provided for caller-side policy.
    pub advisory_ids: Vec<String>,
    /// Intel's `tcbEvaluationDataNumber` for the collateral this verdict was
    /// computed against — i.e. *which* baseline decided `tcb_status`.
    ///
    /// `tcb_status` is meaningless without it. `OutOfDate` does not say "this
    /// host is unpatched"; it says "this host is behind whichever TCB
    /// evaluation data the verifier happened to fetch". Intel publishes at
    /// least two concurrently (`update=early` runs ahead of `update=standard`),
    /// so two verifiers appraising the *same* host at the *same* moment can
    /// legitimately disagree.
    ///
    /// That matters here because a node is judged twice by different code:
    /// this crate (dcap-qvl against Intel PCS) decides admission, and the
    /// mero-tee KMS (Intel Trust Authority) decides key release. The invariant
    /// those two must preserve is `policy_core ⊆ policy_kms` — anything core
    /// admits, the KMS must be willing to serve a key to. Neither side pins its
    /// baseline, so the invariant currently holds only because the KMS
    /// allowlist is the wider of the two. Tighten the KMS to `UpToDate` alone
    /// while core is evaluating against older collateral and the failure is a
    /// node that joins its group and then silently never receives a key.
    ///
    /// Recorded so that divergence is visible in logs and to callers rather
    /// than inferred from a stuck node. `None` when collateral was not fetched
    /// (mock quotes) or the TCB info could not be parsed.
    ///
    /// It is also a gate: [`Self::policy_valid`] refuses a real quote whose
    /// number is below [`crate::DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`] (or
    /// the policy's higher floor) or unknown, because a collateral source
    /// serving an older, still Intel-signed baseline would otherwise make an
    /// out-of-date platform read `UpToDate`. [`Self::is_valid`] ignores it,
    /// like `tcb_status`.
    pub tcb_evaluation_data_number: Option<u32>,
    /// The parsed quote structure.
    ///
    /// Its `body` carries the measurement registers (`mrtd` / `rtmr0..3` /
    /// `mrsignerseam`). These are parsed but NOT compared against anything by this
    /// crate — matching them to an allowlist is the caller's responsibility.
    pub quote: Quote,
}

impl VerificationResult {
    /// Crypto/structural validity ONLY — this is **not** an authorization
    /// decision.
    ///
    /// Returns `true` iff all three built-in checks passed:
    /// - `quote_verified` — DCAP signature + certificate chain verified against
    ///   Intel PCS collateral (for a mock quote this is unconditionally `true`);
    /// - `nonce_verified` — `report_data[0..32]` matched the challenge nonce
    ///   (anti-replay);
    /// - `application_hash_verified` — `report_data[32..64]` matched the
    ///   mandatory app/identity binding.
    ///
    /// It deliberately does **not** consider, and a caller therefore MUST
    /// enforce on top of it:
    /// - **`tcb_status` / `advisory_ids`** — a cryptographically valid quote
    ///   from an `OutOfDate`, `SWHardeningNeeded`, or even `Revoked` platform
    ///   still returns `quote_verified == true`, so `is_valid()` returns `true`.
    ///   Gate on `tcb_status` against an allowlist, failing closed on an empty
    ///   allowlist and on `Revoked`.
    /// - **Measurement registers `mrtd` / `rtmr0..3` / `mrsignerseam`** (in
    ///   `self.quote.body`) — parsed but never compared here. Check them against
    ///   a measurement allowlist to establish *which* workload was attested; a
    ///   valid signature only proves *some* genuine TDX platform produced the
    ///   quote, not that it is the approved one.
    ///
    /// # Never admit on `is_valid()` alone
    /// Admitting a peer, releasing a key, or granting any capability on
    /// `is_valid()` without the TCB + measurement gate trusts *any* well-formed
    /// TDX platform rather than a specific approved one.
    ///
    /// New callers should use [`Self::policy_valid`] instead: it is the
    /// safe-by-construction gate that folds these crypto checks together with a
    /// fail-closed TCB allowlist, the mock decision, the measurement
    /// allowlists, and the app-hash binding, and returns a typed
    /// [`crate::PolicyRejection`].
    ///
    /// Admitting a node already goes through `policy_valid`: a peer
    /// (`Node::identify_peer` in `crates/node/src/node.rs`) and a client are
    /// both checked by `crates/client/src/attest.rs`.
    ///
    /// The enforcement layers below keep their own equivalent enforcement by
    /// design (mode-specific errors `policy_valid` cannot express), and
    /// `is_valid()` stays crypto-only for them:
    /// - `calimero_kms_client::kms` — `enforce_attestation_policy`
    ///   (measurement + TCB allowlists from the signed release policy, for
    ///   the KMS's quote);
    /// - the mero-tee KMS `get_key.rs` `enforce_attestation_policy` on the
    ///   key-release side (external consumer of this crate).
    pub fn is_valid(&self) -> bool {
        self.quote_verified && self.nonce_verified && self.application_hash_verified
    }
}

/// Environment variable naming the endpoint collateral is fetched from.
///
/// Deliberately namespaced rather than reusing dcap-qvl's own `PCCS_URL`: that
/// name already means something slightly different upstream (see
/// [`collateral_source`]), and a variable that silently means two things is
/// worse than a second name.
const COLLATERAL_URL_ENV: &str = "CALIMERO_TEE_COLLATERAL_URL";

/// Resolve the collateral endpoint from an optional configured value.
///
/// Split from [`collateral_source`] so the precedence is testable without
/// mutating process environment, which is racy across threads.
///
/// Blank or whitespace-only is treated as unset: an env var exported empty by
/// a shell or container runtime means "not configured", never "fetch from the
/// empty string".
fn collateral_source_from(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(INTEL_PCS_URL)
        .to_owned()
}

/// The endpoint this node fetches attestation collateral from.
///
/// Defaults to Intel PCS, which is what this crate has always used. The default
/// is deliberately *not* dcap-qvl's [`CollateralClient::from_env`]: that helper
/// reads the same class of setting but falls back to Phala's PCCS, so adopting
/// it would silently redirect every node's collateral source — and the source
/// decides `tcb_status`, hence admission.
///
/// Why this is worth configuring at all: `tcb_status` is only meaningful
/// against the TCB evaluation data that produced it (see
/// [`VerificationResult::tcb_evaluation_data_number`]). Intel publishes
/// several baselines concurrently, and dcap-qvl 0.5.3 sends no `update`
/// parameter on the TCB request, so a node takes whatever the endpoint's
/// default happens to be. Pointing a fleet at one PCCS is the supported way to
/// make every node evaluate against the *same* collateral, rather than hoping
/// the upstream default is stable.
///
/// Pointing at a PCCS also changes one thing inside dcap-qvl: it tries the
/// `rootcacrl` endpoint first and hex-decodes the result, because a PCCS
/// returns that CRL hex-encoded rather than as binary DER. That path falls back
/// cleanly, so it is safe either way — but it is a real behavioural difference,
/// not just a different hostname.
pub(crate) fn collateral_source() -> String {
    collateral_source_from(std::env::var(COLLATERAL_URL_ENV).ok().as_deref())
}

/// Transport that refuses every request and records that one was attempted.
struct NoNetwork<'a>(&'a AtomicBool);

impl HttpClient for NoNetwork<'_> {
    async fn get(&self, url: &str) -> anyhow::Result<HttpResponse> {
        self.0.store(true, Ordering::Relaxed);
        anyhow::bail!("no network in a dry run: {url}")
    }
}

/// Dry-runs `fetch` with no network: dcap-qvl parses the quote before its first request,
/// so a failure before any request is a malformed quote, not a collateral outage.
async fn reject_unparseable_certification_data(
    quote_bytes: &[u8],
    source: &str,
) -> Result<(), AttestationError> {
    let requested = AtomicBool::new(false);
    let probe: CollateralClient<DefaultConfig, _> =
        CollateralClient::new(NoNetwork(&requested), source);
    match probe.fetch(quote_bytes).await {
        Err(err) if !requested.load(Ordering::Relaxed) => Err(
            AttestationError::QuoteParsingFailed(format!("certification data: {err:?}")),
        ),
        _ => Ok(()),
    }
}

/// Reqwest transport that records the status and URL of the last response (`None`: no
/// request or a transport error), since dcap-qvl reports failures as untyped errors.
struct RecordingHttp<'a> {
    client: reqwest::Client,
    last: &'a Mutex<Option<(u16, reqwest::Url)>>,
}

impl HttpClient for RecordingHttp<'_> {
    async fn get(&self, url: &str) -> anyhow::Result<HttpResponse> {
        if let Ok(mut last) = self.last.lock() {
            *last = None;
        }
        let url = reqwest::Url::parse(url)?;
        let resp = self.client.get(url.clone()).send().await?;
        let status = resp.status().as_u16();
        if let Ok(mut last) = self.last.lock() {
            *last = Some((status, url));
        }
        let headers = resp
            .headers()
            .iter()
            .map(|(name, value)| {
                let value = value
                    .to_str()
                    .map_err(|e| anyhow::anyhow!("header {name} is not ASCII: {e}"))?;
                Ok::<_, anyhow::Error>((name.as_str().to_owned(), value.to_owned()))
            })
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        let body = resp.bytes().await?.to_vec();
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

/// True for a 400 or 404 answering the PCK certificate or TCB info request, the two
/// carrying values the node chose. Any other failure can be the source's own.
fn source_refused_node_values(last: Option<&(u16, reqwest::Url)>) -> bool {
    let Some((status, url)) = last else {
        return false;
    };
    let segment = url.path().rsplit('/').next();
    matches!(status, 400 | 404) && matches!(segment, Some(PCK_CERT_SEGMENT | TCB_INFO_SEGMENT))
}

/// Fetch collateral for `quote_bytes` from `source`.
async fn fetch_collateral(
    quote_bytes: &[u8],
    source: &str,
) -> Result<QuoteCollateralV3, AttestationError> {
    let unusable = |err: &dyn std::fmt::Debug| {
        error!(error=?err, source=%source, "Collateral endpoint is not usable");
        AttestationError::CollateralFetchFailed(format!("collateral source {source:?}: {err:?}"))
    };
    // Its TLS offers X25519MLKEM768 first (`calimero_utils_tls`).
    let client = calimero_utils_tls::http_client()
        .timeout(COLLATERAL_TIMEOUT)
        .build()
        .map_err(|err| unusable(&err))?;
    reject_unparseable_certification_data(quote_bytes, source).await?;
    let last = Mutex::new(None);
    let collateral_client: CollateralClient<DefaultConfig, _> = CollateralClient::new(
        RecordingHttp {
            client,
            last: &last,
        },
        source,
    );
    collateral_client.fetch(quote_bytes).await.map_err(|err| {
        error!(error=?err, source=%source, "Failed to fetch collateral");
        let last = last.lock().ok().and_then(|last| last.clone());
        let detail = format!("collateral source {source:?}: {err:?}");
        if source_refused_node_values(last.as_ref()) {
            AttestationError::QuoteVerificationFailed(detail)
        } else {
            AttestationError::CollateralFetchFailed(detail)
        }
    })
}

/// Read Intel's `tcbEvaluationDataNumber` out of fetched collateral.
///
/// Parses the same string dcap-qvl itself deserializes: the collateral carries
/// the *unwrapped* `tcbInfo` object, not the signed `{tcbInfo, signature}`
/// envelope the PCS returns, so this decodes straight into [`DcapTcbInfo`].
///
/// A parse failure degrades to `None` and is logged rather than surfaced as an
/// error here; [`VerificationResult::policy_valid`] refuses a real quote whose
/// number is `None`, and dcap-qvl fails the signature check on TCB info it
/// cannot parse either.
pub(crate) fn tcb_evaluation_data_number_of(tcb_info_json: &str) -> Option<u32> {
    match serde_json::from_str::<DcapTcbInfo>(tcb_info_json) {
        Ok(info) => Some(info.tcb_evaluation_data_number),
        Err(err) => {
            warn!(error=?err, "Could not read tcbEvaluationDataNumber from collateral");
            None
        }
    }
}

/// The part of a signed collateral object (TCB info, QE identity) that says
/// until when Intel stands behind it.
#[derive(Deserialize)]
struct CollateralValidity {
    #[serde(rename = "nextUpdate")]
    next_update: String,
}

/// Refuse collateral Intel has already superseded: TCB info or QE identity
/// whose `nextUpdate` is before `now` (seconds since the epoch), or unreadable.
///
/// Intel signs each baseline once and never revokes it, so the signature alone
/// cannot tell current collateral from collateral a source has kept serving
/// after a newer baseline replaced it; `nextUpdate` is the date past which
/// Intel no longer vouches for it. dcap-qvl 0.5.3 also fails `verify` on an
/// expired one, but only as an untyped signature failure: checked here, before
/// verification, it is refused whatever the dcap-qvl version, and reported for
/// what it is — the source's failure (`CollateralFetchFailed`: no verdict, fail
/// closed), not the node's.
fn refuse_expired_collateral(
    collateral: &QuoteCollateralV3,
    now: u64,
    source: &str,
) -> Result<(), AttestationError> {
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    for (name, json) in [
        ("TCB info", &collateral.tcb_info),
        ("QE identity", &collateral.qe_identity),
    ] {
        let Some(next_update) = serde_json::from_str::<CollateralValidity>(json)
            .ok()
            .and_then(|validity| OffsetDateTime::parse(&validity.next_update, &Rfc3339).ok())
        else {
            return Err(AttestationError::CollateralFetchFailed(format!(
                "collateral source {source:?}: {name} has no readable nextUpdate"
            )));
        };
        if now > next_update.unix_timestamp() {
            error!(source=%source, %next_update, "Collateral source served expired {name}");
            return Err(AttestationError::CollateralFetchFailed(format!(
                "collateral source {source:?}: {name} expired at {next_update} (nextUpdate); \
                 the source serves superseded collateral"
            )));
        }
    }
    Ok(())
}

/// `TDATTRIBUTES.DEBUG` is bit 0 of the little-endian `TDATTRIBUTES` field.
pub(crate) fn is_debug_td(tdattributes: &[u8; 8]) -> bool {
    tdattributes[0] & 1 == 1
}

/// Verify a TDX attestation quote.
///
/// This performs **crypto/structural verification only**: it checks the DCAP
/// signature/collateral, matches the nonce, and matches the mandatory app-hash
/// binding. It does **not** make an authorization decision. The returned
/// [`VerificationResult`] carries `tcb_status`, `advisory_ids`, and the parsed
/// measurement registers (`quote.body.mrtd` / `rtmr0..3`) so the caller can
/// apply its own policy — see [`VerificationResult::is_valid`] for the full
/// contract and the list of enforcement call sites.
///
/// # Caller contract
/// A successful (`is_valid() == true`) result means only that *some* genuine TDX
/// platform produced a fresh quote bound to `expected_app_hash`. Callers MUST
/// additionally enforce:
/// - a `tcb_status` allowlist (fail closed on empty allowlist and on `Revoked`);
/// - a measurement allowlist over `mrtd` / `rtmr0..3` to pin *which* workload;
/// - the mock-vs-real acceptance policy (`is_mock_quote` routes here vs.
///   `verify_mock_attestation`; this function never runs for mock quotes).
///
/// # Arguments
/// * `quote_bytes` - Raw quote bytes to verify.
/// * `nonce` - Expected 32-byte nonce that should be in report_data[0..32].
/// * `expected_app_hash` - Mandatory expected 32-byte app hash that must be in report_data[32..64].
///   Binding the attestation to an application/identity is required; there is no
///   "skip" path that would otherwise leave the quote unbound yet considered valid.
///   (An earlier `Option`-based signature that defaulted the check open via
///   `unwrap_or(true)` has been removed — the binding is now unconditional.)
///
/// # Returns
/// A `VerificationResult` with the verification status for each check.
///
/// # Errors
/// Returns an error if the quote cannot be parsed or if collateral fetch fails,
/// which includes a source serving collateral past its `nextUpdate`
/// (`CollateralFetchFailed`).
pub async fn verify_attestation(
    quote_bytes: &[u8],
    nonce: &[u8; 32],
    expected_app_hash: &[u8; 32],
) -> Result<VerificationResult, AttestationError> {
    // Parse TDX quote
    let tdx_quote = parse_tdx_quote(quote_bytes).inspect_err(|err| {
        error!(error=?err, "Failed to parse TDX quote");
    })?;

    info!("Quote parsed successfully");

    // Extract report data from quote
    let report_data = tdx_quote.report_input_data();
    let report_data_hex = hex::encode(report_data);
    info!(report_data=%report_data_hex, "Extracted report data from quote");

    // Fetch collateral from the configured source (Intel PCS unless overridden).
    let collateral_source = collateral_source();
    let collateral = fetch_collateral(quote_bytes, &collateral_source).await?;

    // Named, because which endpoint served the collateral decides `tcb_status`
    // and `tcb_evaluation_data_number` below.
    info!(source=%collateral_source, "Collateral fetched");

    // Verify quote signature and certificate chain
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|err| {
            error!(error=?err, "Failed to get current time");
            AttestationError::SystemTimeError(err.to_string())
        })?
        .as_secs();

    refuse_expired_collateral(&collateral, now, &collateral_source)?;

    let tcb_evaluation_data_number = tcb_evaluation_data_number_of(&collateral.tcb_info);

    let debug_td = is_debug_td(&tdx_quote.body.tdattributes);
    if debug_td {
        error!(
            tdattributes=%hex::encode(tdx_quote.body.tdattributes),
            "Quote is from a debug TD, whose memory its host can read: REJECTED"
        );
    }

    let (signature_verified, tcb_status, advisory_ids) = match verify(quote_bytes, &collateral, now)
    {
        Ok(verified_report) => {
            info!("Quote cryptographic verification: PASSED");
            info!(
                tcb_status = %verified_report.status,
                advisory_ids = ?verified_report.advisory_ids,
                "Quote TCB status extracted from DCAP verification"
            );
            (
                true,
                Some(verified_report.status),
                verified_report.advisory_ids,
            )
        }
        Err(err) => {
            error!(error=?err, "Quote cryptographic verification: FAILED");
            (false, None, Vec::new())
        }
    };
    let quote_verified = signature_verified && !debug_td;

    // Verify nonce matches report_data[0..32]
    let nonce_verified = &report_data[..32] == nonce;
    if nonce_verified {
        info!("Nonce verification: PASSED");
    } else {
        error!(
            expected=%hex::encode(nonce),
            actual=%hex::encode(&report_data[..32]),
            "Nonce verification: FAILED"
        );
    }

    // Verify application hash matches report_data[32..64] (mandatory binding)
    let actual_hash = &report_data[32..64];
    let application_hash_verified = actual_hash == expected_app_hash;
    if application_hash_verified {
        info!("Application hash verification: PASSED");
    } else {
        error!(
            expected=%hex::encode(expected_app_hash),
            actual=%hex::encode(actual_hash),
            "Application hash verification: FAILED"
        );
    }

    // Convert tdx_quote to our serializable Quote type
    let quote = Quote::try_from(tdx_quote).map_err(|err| {
        error!(error=%err, "Failed to convert TDX quote to serializable format");
        AttestationError::QuoteConversionFailed(err.to_string())
    })?;

    let result = VerificationResult {
        quote_verified,
        nonce_verified,
        application_hash_verified,
        tcb_status,
        advisory_ids,
        tcb_evaluation_data_number,
        quote,
    };

    // Logged next to the status it qualifies: a bare `OutOfDate` in a log is
    // not actionable without knowing which baseline produced it.
    info!(
        tcb_status = ?result.tcb_status,
        tcb_evaluation_data_number = ?result.tcb_evaluation_data_number,
        "TCB verdict and the collateral baseline it was measured against"
    );

    if result.is_valid() {
        info!("Overall verification: PASSED");
    } else {
        error!("Overall verification: FAILED");
    }

    Ok(result)
}

/// Verify a mock TEE attestation for development/testing.
///
/// This function verifies mock attestations generated on non-Linux platforms.
/// It extracts the report data from the mock quote format and verifies the nonce
/// and optional application hash match.
///
/// # Arguments
/// * `quote_bytes` - Raw mock quote bytes.
/// * `nonce` - Expected 32-byte nonce.
/// * `expected_app_hash` - Mandatory expected 32-byte app hash.
///
/// # Returns
/// A `VerificationResult` where `quote_verified` is always `true` for mock quotes
/// (since there's no cryptographic signature to verify).
///
/// # Security Warning
/// This function bypasses all cryptographic verification. It should ONLY be used
/// for development and testing purposes.
#[cfg(feature = "mock-attestation")]
pub fn verify_mock_attestation(
    quote_bytes: &[u8],
    nonce: &[u8; 32],
    expected_app_hash: &[u8; 32],
) -> Result<VerificationResult, AttestationError> {
    use crate::generate::create_mock_quote;

    warn!("Verifying MOCK attestation - NOT FOR PRODUCTION USE");

    // Verify this is actually a mock quote
    if !is_mock_quote(quote_bytes) {
        return Err(AttestationError::QuoteParsingFailed(
            "Not a valid mock quote - missing MOCK_TDX_QUOTE_V1 header".to_owned(),
        ));
    }

    // Extract report data from mock quote
    // Format: MOCK_TDX_QUOTE_V1 (17 bytes) || report_data (64 bytes) || padding
    let header_len = MOCK_QUOTE_HEADER.len();
    if quote_bytes.len() < header_len + 64 {
        return Err(AttestationError::QuoteParsingFailed(
            "Mock quote too short to contain report data".to_owned(),
        ));
    }

    let report_data = &quote_bytes[header_len..header_len + 64];
    let report_data_hex = hex::encode(report_data);
    info!(report_data=%report_data_hex, "Extracted report data from mock quote");

    // Verify nonce matches report_data[0..32]
    let nonce_verified = &report_data[..32] == nonce;
    if nonce_verified {
        info!("Nonce verification: PASSED");
    } else {
        error!(
            expected=%hex::encode(nonce),
            actual=%hex::encode(&report_data[..32]),
            "Nonce verification: FAILED"
        );
    }

    // Verify application hash matches report_data[32..64] (mandatory binding)
    let actual_hash = &report_data[32..64];
    let application_hash_verified = actual_hash == expected_app_hash;
    if application_hash_verified {
        info!("Application hash verification: PASSED");
    } else {
        error!(
            expected=%hex::encode(expected_app_hash),
            actual=%hex::encode(actual_hash),
            "Application hash verification: FAILED"
        );
    }

    // Create a mock quote structure with the report data
    let mut mock_report_data = [0u8; 64];
    mock_report_data.copy_from_slice(report_data);
    let quote = create_mock_quote(&mock_report_data);

    let result = VerificationResult {
        quote_verified: true, // Mock quotes always pass signature verification
        nonce_verified,
        application_hash_verified,
        tcb_status: Some("Mock".to_owned()),
        advisory_ids: Vec::new(),
        // No collateral is fetched for a mock quote, so there is no baseline.
        tcb_evaluation_data_number: None,
        quote,
    };

    if result.is_valid() {
        info!("Overall mock verification: PASSED");
    } else {
        warn!("Overall mock verification: FAILED (nonce or app_hash mismatch)");
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use axum::http::{StatusCode, Uri};
    use axum::Router;
    use dcap_qvl::collateral::INTEL_PCS_URL;

    use super::{
        collateral_source_from, fetch_collateral, is_debug_td, refuse_expired_collateral,
        tcb_evaluation_data_number_of, verify_attestation,
    };
    use crate::AttestationError;

    const BEGIN: &[u8] = b"-----BEGIN CERTIFICATE-----\n";

    #[test]
    fn a_td_with_the_debug_bit_set_is_a_debug_td() {
        assert!(is_debug_td(&[0x01, 0, 0, 0, 0, 0, 0, 0]));
        // Other attribute bits set alongside DEBUG do not hide it.
        assert!(is_debug_td(&[0x01, 0, 0, 0, 0x10, 0, 0, 0x40]));
    }

    #[test]
    fn other_attribute_bits_are_not_debug() {
        assert!(!is_debug_td(&[0; 8]));
        // SEPT_VE_DISABLE (bit 28) is set on production GCP TDs.
        assert!(!is_debug_td(&[0, 0, 0, 0x10, 0, 0, 0, 0]));
        // DEBUG is bit 0 of byte 0, not the top bit of the last byte.
        assert!(!is_debug_td(&[0, 0, 0, 0, 0, 0, 0, 0x01]));
        assert!(!is_debug_td(&[0x02, 0, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn a_real_production_quote_is_not_a_debug_td() {
        let quote = tdx_quote::Quote::from_bytes(include_bytes!("../tests/fixtures/tdx_quote"))
            .expect("fixture parses");
        assert!(!is_debug_td(&quote.body.tdattributes));
    }

    /// The default must stay Intel PCS. Changing it changes which collateral a
    /// node is judged against, and therefore which hosts it admits.
    #[test]
    fn defaults_to_intel_pcs_when_unconfigured() {
        assert_eq!(collateral_source_from(None), INTEL_PCS_URL);
    }

    /// An env var exported empty by a shell or container runtime means "not
    /// configured" -- never "fetch from the empty string", which would turn a
    /// blank setting into a fetch failure on every attestation.
    #[test]
    fn blank_configuration_is_treated_as_unset() {
        for blank in ["", "   ", "\t", "\n", " \t\n "] {
            assert_eq!(
                collateral_source_from(Some(blank)),
                INTEL_PCS_URL,
                "blank value {blank:?} should fall back to the default"
            );
        }
    }

    #[test]
    fn an_explicit_endpoint_wins() {
        assert_eq!(
            collateral_source_from(Some("https://pccs.example.test")),
            "https://pccs.example.test"
        );
    }

    /// Surrounding whitespace is stripped rather than passed through: a URL
    /// with a stray newline from a config file or secret mount would otherwise
    /// fail to parse, and the error would name the endpoint rather than the
    /// whitespace.
    #[test]
    fn surrounding_whitespace_is_stripped() {
        assert_eq!(
            collateral_source_from(Some("  https://pccs.example.test\n")),
            "https://pccs.example.test"
        );
    }

    /// Shaped like the `tcbInfo` object Intel's PCS returns (and like what
    /// dcap-qvl stores after unwrapping the signed envelope), trimmed to the
    /// fields `TcbInfo` requires. The number is the one Intel began serving to
    /// `update=early` callers on 2026-08-11, and the one Intel Trust Authority
    /// reported for a Calimero node on 2026-09-11.
    fn tcb_info_json(evaluation_data_number: u32) -> String {
        format!(
            r#"{{
              "id": "TDX",
              "version": 3,
              "issueDate": "2026-08-11T00:00:00Z",
              "nextUpdate": "2026-09-10T00:00:00Z",
              "fmspc": "B0C06F000000",
              "pceId": "0000",
              "tcbType": 0,
              "tcbEvaluationDataNumber": {evaluation_data_number},
              "tcbLevels": []
            }}"#
        )
    }

    #[test]
    fn reads_the_evaluation_data_number_from_collateral() {
        assert_eq!(tcb_evaluation_data_number_of(&tcb_info_json(22)), Some(22));
    }

    /// The whole point of recording it: `early` (22) and `standard` (20) are
    /// live at the same time, so the number is what distinguishes two verifiers
    /// that disagree about one host from two that were asked different
    /// questions.
    #[test]
    fn distinguishes_the_early_and_standard_baselines() {
        let early = tcb_evaluation_data_number_of(&tcb_info_json(22));
        let standard = tcb_evaluation_data_number_of(&tcb_info_json(20));

        assert_eq!(early, Some(22));
        assert_eq!(standard, Some(20));
        assert_ne!(early, standard);
    }

    /// Unreadable collateral reads as `None` here; `policy_valid` is what
    /// refuses it.
    #[test]
    fn unparseable_collateral_degrades_to_none() {
        assert_eq!(tcb_evaluation_data_number_of("not json"), None);
        assert_eq!(tcb_evaluation_data_number_of("{}"), None);
        assert_eq!(tcb_evaluation_data_number_of(""), None);
    }

    /// Guards the envelope-vs-inner-object distinction. dcap-qvl stores the
    /// unwrapped `tcbInfo`; if a future version stored the signed envelope
    /// instead, this parse would silently start returning `None` and the
    /// divergence signal would go quiet without anything failing.
    #[test]
    fn does_not_accept_the_signed_envelope() {
        let envelope = format!(r#"{{"tcbInfo": {}, "signature": "ab"}}"#, tcb_info_json(22));
        assert_eq!(tcb_evaluation_data_number_of(&envelope), None);
    }

    fn fixture_collateral() -> dcap_qvl::QuoteCollateralV3 {
        serde_json::from_slice(include_bytes!(
            "../tests/fixtures/tdx_quote_collateral.json"
        ))
        .expect("fixture collateral parses")
    }

    fn unix(rfc3339: &str) -> u64 {
        let at =
            time::OffsetDateTime::parse(rfc3339, &time::format_description::well_known::Rfc3339)
                .expect("a valid timestamp");
        u64::try_from(at.unix_timestamp()).expect("after the epoch")
    }

    /// The fixture's TCB info says `nextUpdate` 2025-07-19T10:16:03Z: Intel no
    /// longer vouches for it after that, so a source still serving it is refused,
    /// as an unusable source rather than a verdict on the node.
    #[test]
    fn collateral_past_its_next_update_is_refused() {
        let collateral = fixture_collateral();
        for now in [unix("2025-07-19T10:16:04Z"), unix("2026-11-24T00:00:00Z")] {
            let err = refuse_expired_collateral(&collateral, now, "https://pccs.test")
                .expect_err("expired collateral");
            assert!(
                matches!(&err, AttestationError::CollateralFetchFailed(m) if m.contains("TCB info expired")),
                "got {err:?}"
            );
        }
    }

    /// Inside both windows (the QE identity's `nextUpdate`, 10:32:27, is the
    /// later one) the collateral is current.
    #[test]
    fn collateral_before_its_next_update_is_current() {
        let collateral = fixture_collateral();
        for now in [unix("2025-06-20T00:00:00Z"), unix("2025-07-19T10:16:03Z")] {
            refuse_expired_collateral(&collateral, now, "https://pccs.test")
                .expect("current collateral");
        }
    }

    /// Each signed object has its own window: an expired QE identity is refused
    /// even when the TCB info beside it is current.
    #[test]
    fn an_expired_qe_identity_is_refused_too() {
        let mut collateral = fixture_collateral();
        collateral.tcb_info = collateral
            .tcb_info
            .replace("2025-07-19T10:16:03Z", "2099-01-01T00:00:00Z");
        let err = refuse_expired_collateral(&collateral, unix("2026-11-24T00:00:00Z"), "s")
            .expect_err("expired QE identity");
        assert!(
            matches!(&err, AttestationError::CollateralFetchFailed(m) if m.contains("QE identity expired")),
            "got {err:?}"
        );
    }

    /// No readable `nextUpdate` is no evidence the collateral is current.
    #[test]
    fn collateral_without_a_readable_next_update_is_refused() {
        let mut collateral = fixture_collateral();
        collateral.tcb_info = collateral
            .tcb_info
            .replace("2025-07-19T10:16:03Z", "next month");
        let err = refuse_expired_collateral(&collateral, unix("2025-06-20T00:00:00Z"), "s")
            .expect_err("unreadable nextUpdate");
        assert!(
            matches!(&err, AttestationError::CollateralFetchFailed(m) if m.contains("no readable nextUpdate")),
            "got {err:?}"
        );
    }

    /// The PCK chain is the node's own bytes: when it is garbage the quote is
    /// malformed, which is a refusal and never a collateral outage.
    #[tokio::test]
    async fn a_quote_with_garbage_certification_data_is_a_parse_failure_not_a_fetch_failure() {
        let mut quote = include_bytes!("../tests/fixtures/tdx_quote").to_vec();
        let start = quote
            .windows(BEGIN.len())
            .position(|w| w == BEGIN)
            .expect("fixture embeds a PCK chain")
            + BEGIN.len();
        quote[start..start + 64].fill(b'!');

        let err = verify_attestation(&quote, &[0; 32], &[0; 32])
            .await
            .expect_err("a quote with a garbage PCK chain must not verify");
        assert!(
            matches!(err, AttestationError::QuoteParsingFailed(_)),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn a_well_formed_quote_passes_the_dry_run_and_reaches_the_network_step() {
        let quote = include_bytes!("../tests/fixtures/tdx_quote");
        super::reject_unparseable_certification_data(quote, INTEL_PCS_URL)
            .await
            .expect("the fixture's certification data parses");
    }

    /// DER of a CRL distribution points extension naming one URI. rcgen's own encoder
    /// nests the name in an extra SEQUENCE that dcap-qvl does not read as a full name.
    fn crl_distribution_point_der(uri: &str) -> Vec<u8> {
        let wrap = |tag: u8, inner: Vec<u8>| {
            let mut out = vec![tag, inner.len() as u8];
            out.extend(inner);
            out
        };
        let name = wrap(0xa0, wrap(0xa0, wrap(0x86, uri.as_bytes().to_vec())));
        wrap(0x30, wrap(0x30, name))
    }

    /// Serves the status `status_of` picks for the last path segment of each request, with
    /// issuer-chain headers on every answer. The QE identity chain is a root whose CRL
    /// distribution point is `<source>/root.crl`, so dcap-qvl's fallback stays local.
    async fn collateral_source_routing(
        status_of: impl Fn(&str) -> StatusCode + Clone + Send + Sync + 'static,
    ) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut params = rcgen::CertificateParams::default();
        params.custom_extensions = vec![rcgen::CustomExtension::from_oid_content(
            &[2, 5, 29, 31],
            crl_distribution_point_der(&format!("{url}/root.crl")),
        )];
        let key = rcgen::KeyPair::generate().unwrap();
        let chain = params.self_signed(&key).unwrap().pem().replace('\n', "%0A");
        let app = Router::new().fallback(move |uri: Uri| {
            let status = status_of(uri.path().rsplit('/').next().unwrap_or_default());
            let chain = chain.clone();
            async move {
                (
                    status,
                    [
                        ("SGX-PCK-CRL-Issuer-Chain", chain.clone()),
                        ("SGX-TCB-Info-Issuer-Chain", chain.clone()),
                        ("SGX-Enclave-Identity-Issuer-Chain", chain),
                    ],
                    "{}",
                )
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    async fn collateral_source_answering(status: StatusCode) -> String {
        collateral_source_routing(move |_| status).await
    }

    async fn failure_with(source: &str) -> AttestationError {
        let quote = include_bytes!("../tests/fixtures/tdx_quote");
        fetch_collateral(quote, source).await.expect_err("fails")
    }

    /// The TCB info request carries the node's FMSPC: the source refusing it is a verdict.
    #[tokio::test]
    async fn a_source_refusing_the_nodes_tcb_info_request_is_a_verdict() {
        for status in [StatusCode::NOT_FOUND, StatusCode::BAD_REQUEST] {
            let source =
                collateral_source_routing(
                    move |s| if s == "tcb" { status } else { StatusCode::OK },
                )
                .await;
            let err = failure_with(&source).await;
            assert!(
                matches!(err, AttestationError::QuoteVerificationFailed(_)),
                "{status}: got {err:?}"
            );
        }
    }

    /// Misconfiguration or credentials: says nothing about the node.
    #[test]
    fn only_a_400_or_404_on_pck_cert_or_tcb_is_a_verdict() {
        let at = |status, path: &str| {
            let url = reqwest::Url::parse(&format!("https://pccs.test{path}")).unwrap();
            super::source_refused_node_values(Some(&(status, url)))
        };
        let pck = "/sgx/certification/v4/pckcert?qeid=00";
        assert!(at(404, pck) && at(400, pck));
        assert!(
            at(404, "/tdx/certification/v4/tcb?fmspc=00") && at(400, "/tdx/certification/v4/tcb")
        );
        assert!(!at(403, pck) && !at(401, pck) && !at(500, pck));
        assert!(
            !at(404, "/sgx/certification/v4/pckcrl")
                && !at(404, "/tdx/certification/v4/qe/identity")
        );
        assert!(!at(404, "/tcb/other") && !at(404, "/x/mytcb"));
        assert!(!super::source_refused_node_values(None));
    }

    #[tokio::test]
    async fn a_source_answering_403_or_401_to_everything_is_an_outage() {
        for status in [StatusCode::FORBIDDEN, StatusCode::UNAUTHORIZED] {
            let err = failure_with(&collateral_source_answering(status).await).await;
            assert!(
                matches!(err, AttestationError::CollateralFetchFailed(_)),
                "{status}: got {err:?}"
            );
        }
    }

    /// The CRL and QE identity requests carry nothing the node chose.
    #[tokio::test]
    async fn a_404_on_a_request_the_node_did_not_parameterise_is_an_outage() {
        for missing in ["pckcrl", "identity"] {
            let source = collateral_source_routing(move |s| {
                if s == missing {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::OK
                }
            })
            .await;
            let err = failure_with(&source).await;
            assert!(
                matches!(err, AttestationError::CollateralFetchFailed(_)),
                "{missing}: got {err:?}"
            );
        }
    }

    /// The CRL distribution point URL comes from the source's own header, not the node.
    #[tokio::test]
    async fn a_404_from_the_root_crl_distribution_point_is_an_outage() {
        let source = collateral_source_routing(|s| {
            if matches!(s, "rootcacrl" | "root.crl") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            }
        })
        .await;
        let err = failure_with(&source).await;
        assert!(
            matches!(err, AttestationError::CollateralFetchFailed(_)),
            "got {err:?}"
        );
    }

    #[tokio::test]
    async fn a_collateral_source_that_is_down_or_throttling_is_an_outage() {
        let quote = include_bytes!("../tests/fixtures/tdx_quote");
        for status in [
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_EARLY,
            StatusCode::TOO_MANY_REQUESTS,
        ] {
            let source = collateral_source_answering(status).await;
            let err = fetch_collateral(quote, &source).await.expect_err("down");
            assert!(
                matches!(err, AttestationError::CollateralFetchFailed(_)),
                "{status}: got {err:?}"
            );
        }
    }

    /// The collateral client's TLS offers the hybrid post-quantum key exchange
    /// first.
    #[tokio::test]
    async fn the_collateral_client_offers_x25519mlkem768_first() {
        let (addr, offered) = calimero_utils_tls::testing::offered_groups().await;
        let _refused = failure_with(&format!("https://127.0.0.1:{}", addr.port())).await;
        assert_eq!(
            offered.await.unwrap().first(),
            Some(&calimero_utils_tls::testing::FIRST_OFFERED)
        );
    }

    #[tokio::test]
    async fn an_unreachable_collateral_source_is_an_outage() {
        let quote = include_bytes!("../tests/fixtures/tdx_quote");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let err = fetch_collateral(quote, &source).await.expect_err("refused");
        assert!(
            matches!(err, AttestationError::CollateralFetchFailed(_)),
            "got {err:?}"
        );
    }
}
