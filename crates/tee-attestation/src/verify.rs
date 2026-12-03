//! Quote verification: is this a fresh quote from a genuine, non-debug TD,
//! bound to what the caller expects?
//!
//! [`verify_attestation`] answers only that. Whether the platform's TCB and the
//! measured image are ones to trust is policy:
//! [`VerificationResult::policy_valid`] (`policy.rs`).
//!
//! Spec: [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).

use std::time::{SystemTime, UNIX_EPOCH};

use tracing::{error, info};

use crate::collateral::{
    collateral_source, fetch_collateral, refuse_expired_collateral, tcb_evaluation_data_number_of,
};
use crate::error::AttestationError;
use crate::quote::{is_debug_td, parse_tdx_quote, to_quote, Quote};
use crate::report_data::ReportDataCheck;

#[cfg(test)]
mod tests;

/// What verifying a quote established, and what a policy needs to judge it.
///
/// Not an authorization verdict: `tcb_status`, `tcb_evaluation_data_number`
/// and the measurement registers in `quote.body` are reported, not judged. Use
/// [`Self::policy_valid`] to admit anything.
#[derive(Debug, Clone)]
pub struct VerificationResult {
    /// The signature chain verifies against the collateral, and the TD is not
    /// a debug TD (`TDATTRIBUTES.DEBUG`), whose memory its host can read while
    /// it reports a production TD's measurements.
    pub quote_verified: bool,
    /// Report data bytes `0..32` are the expected nonce.
    pub nonce_verified: bool,
    /// Report data bytes `32..64` are the expected application hash.
    pub application_hash_verified: bool,
    /// DCAP's TCB status for the platform (`UpToDate`, `OutOfDate`,
    /// `Revoked`, ...), or `Mock`. `None` when the signature did not verify.
    pub tcb_status: Option<String>,
    /// Intel security advisories DCAP reported for the platform.
    pub advisory_ids: Vec<String>,
    /// Intel's `tcbEvaluationDataNumber` for the collateral `tcb_status` was
    /// computed against: which baseline decided it.
    ///
    /// Intel publishes several baselines at once, so `OutOfDate` means "behind
    /// the baseline this verifier fetched", and two verifiers can disagree
    /// about one host. Admission (this crate) and key release (mero-kms, on
    /// Intel Trust Authority) must keep `policy_core ⊆ policy_kms`: logging the
    /// number makes a divergence visible. `policy_valid` also refuses one below
    /// [`crate::DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`] or unknown. `None` for
    /// a mock quote, or TCB info that does not parse.
    pub tcb_evaluation_data_number: Option<u32>,
    /// The quote, with the measurement registers a policy compares.
    pub quote: Quote,
}

impl VerificationResult {
    /// `quote_verified && nonce_verified && application_hash_verified`.
    ///
    /// Crypto and structure only: true for a quote from a `Revoked` platform
    /// or any image at all. Never admit or release a key on it alone; use
    /// [`Self::policy_valid`]. It stays crypto-only because the KMS checks
    /// (`calimero-kms-client`'s `enforce_attestation_policy`, mero-kms's
    /// `get_key.rs`) build their own policy on it.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.quote_verified && self.nonce_verified && self.application_hash_verified
    }
}

/// Verify a TDX quote against collateral fetched now, and check its report
/// data is `nonce || expected_app_hash`.
///
/// The app hash is required: a quote that binds nothing is no authorization
/// for anything, so there is no way to skip that check.
///
/// # Errors
/// - `QuoteParsingFailed` when the quote or its certification data does not
///   parse;
/// - `QuoteVerificationFailed` when the collateral source refuses the node's
///   own PCK or TCB request;
/// - `CollateralFetchFailed` when no verdict could be reached: the source is
///   unreachable, refuses us, or serves collateral past its `nextUpdate`.
///
/// A signature that does not verify is not an error: it is
/// `quote_verified == false`.
pub async fn verify_attestation(
    quote_bytes: &[u8],
    nonce: &[u8; 32],
    expected_app_hash: &[u8; 32],
) -> Result<VerificationResult, AttestationError> {
    let tdx_quote = parse_tdx_quote(quote_bytes)
        .inspect_err(|err| error!(error = ?err, "Failed to parse TDX quote"))?;
    let report_data = tdx_quote.report_input_data();
    info!(report_data = %hex::encode(report_data), "Quote parsed");

    let source = collateral_source();
    let collateral = fetch_collateral(quote_bytes, &source).await?;
    // Named, because the source decides `tcb_status`.
    info!(%source, "Collateral fetched");

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| AttestationError::SystemTimeError(err.to_string()))?
        .as_secs();
    refuse_expired_collateral(&collateral, now, &source)?;

    let (signature_verified, tcb_status, advisory_ids) = match dcap_qvl::verify::verify(
        quote_bytes,
        &collateral,
        now,
    ) {
        Ok(report) => {
            info!(tcb_status = %report.status, advisory_ids = ?report.advisory_ids, "Quote cryptographic verification: PASSED");
            (true, Some(report.status), report.advisory_ids)
        }
        Err(err) => {
            error!(error = ?err, "Quote cryptographic verification: FAILED");
            (false, None, Vec::new())
        }
    };

    let debug_td = is_debug_td(&tdx_quote.body.tdattributes);
    if debug_td {
        error!(
            tdattributes = %hex::encode(tdx_quote.body.tdattributes),
            "Quote is from a debug TD, whose memory its host can read: REJECTED"
        );
    }

    let check = ReportDataCheck::of(&report_data, nonce, expected_app_hash);
    let result = VerificationResult {
        quote_verified: signature_verified && !debug_td,
        nonce_verified: check.nonce_verified,
        application_hash_verified: check.application_hash_verified,
        tcb_status,
        advisory_ids,
        tcb_evaluation_data_number: tcb_evaluation_data_number_of(&collateral.tcb_info),
        quote: to_quote(tdx_quote)?,
    };

    // A bare `OutOfDate` is not actionable without the baseline that produced it.
    info!(
        tcb_status = ?result.tcb_status,
        tcb_evaluation_data_number = ?result.tcb_evaluation_data_number,
        valid = result.is_valid(),
        "Quote verified"
    );
    Ok(result)
}
