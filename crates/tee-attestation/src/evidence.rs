//! Offline verification of attestation **evidence**: a quote together with the
//! collateral it was appraised against and the time of that appraisal.
//!
//! [`verify_attestation`](crate::verify_attestation) fetches collateral from the
//! network and appraises the quote *now*. That suits a node deciding whether to
//! admit a TEE. It does not suit a check that every node must repeat and agree
//! on, such as the governance apply of a TEE's evidence. Collateral expires,
//! Intel revises TCB levels, and a node replaying the op log months later
//! would reach a different verdict, or none at all without network access.
//!
//! [`verify_evidence`] is a pure function of its inputs, so every node reaches
//! the same verdict. The collateral is signed by Intel, so whoever assembled the
//! evidence cannot forge it. What they do choose is `attested_at`, the moment
//! the collateral is judged at. It must fall inside that collateral's validity
//! window, and it fixes the TCB status as of that moment, not as of today.

//!
//! Spec: [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).

use dcap_qvl::QuoteCollateralV3;

use crate::error::AttestationError;
#[cfg(feature = "mock-attestation")]
use crate::mock::{is_mock_quote, mock_report_data};
use crate::quote::{is_debug_td, parse_tdx_quote, to_quote, Quote};

#[cfg(test)]
mod tests;

/// What an offline check of attestation evidence established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceVerdict {
    /// A mock quote, accepted only by a build with the `mock-attestation`
    /// feature. The caller decides whether its policy admits one.
    pub is_mock: bool,
    /// DCAP's TCB status for the platform as of `attested_at`, or `"Mock"`.
    pub tcb_status: String,
    /// The measurement registers, hex-encoded exactly as admission records them.
    pub mrtd: String,
    pub rtmr0: String,
    pub rtmr1: String,
    pub rtmr2: String,
    pub rtmr3: String,
}

/// Verify attestation evidence without the network.
///
/// Succeeds only when the quote is a genuine TDX quote whose signature chain
/// verifies against `collateral` at `attested_at` (seconds since the epoch), and
/// whose report data binds `bound_key_hash` in bytes `32..64`. That binding is
/// what ties the quote to one specific signing key.
///
/// Under the `mock-attestation` feature, a mock quote is accepted with
/// `collateral = None` and reported with `is_mock = true`. Without the feature,
/// a mock quote fails to parse like any other malformed quote.
///
/// # Errors
/// - `QuoteParsingFailed` if the quote does not parse;
/// - `CollateralFetchFailed` if a real quote comes without collateral;
/// - `QuoteVerificationFailed` if the signature chain does not verify, or the
///   quote is from a debug TD (`TDATTRIBUTES.DEBUG`);
/// - `ApplicationHashMismatch` if the quote binds a different key.
pub fn verify_evidence(
    quote_bytes: &[u8],
    collateral: Option<&QuoteCollateralV3>,
    attested_at: u64,
    bound_key_hash: &[u8; 32],
) -> Result<EvidenceVerdict, AttestationError> {
    #[cfg(feature = "mock-attestation")]
    if is_mock_quote(quote_bytes) {
        return verify_mock_evidence(quote_bytes, bound_key_hash);
    }

    let tdx_quote = parse_tdx_quote(quote_bytes)?;
    // As `verify_attestation`: a debug TD reports a production TD's
    // measurements while its host can read its memory.
    if is_debug_td(&tdx_quote.body.tdattributes) {
        return Err(AttestationError::QuoteVerificationFailed(
            "the quote is from a debug TD".to_owned(),
        ));
    }
    let collateral = collateral.ok_or_else(|| {
        AttestationError::CollateralFetchFailed(
            "evidence for a real quote must carry the collateral it was appraised against"
                .to_owned(),
        )
    })?;
    let report = dcap_qvl::verify::verify(quote_bytes, collateral, attested_at)
        .map_err(|err| AttestationError::QuoteVerificationFailed(format!("{err:?}")))?;

    check_binding(&tdx_quote.report_input_data()[32..64], bound_key_hash)?;

    Ok(verdict(to_quote(tdx_quote)?, report.status, false))
}

/// The 64 report data bytes a quote carries, read without verifying anything.
///
/// A structural read: it says what the quote claims to commit to, not that the
/// claim is signed. Use it where the signature is checked elsewhere (offline
/// evidence, the admitting node's DCAP check) and every node must still see the
/// same commitment.
///
/// # Errors
/// `QuoteParsingFailed` if the bytes are not a quote.
pub fn quote_report_data(quote_bytes: &[u8]) -> Result<[u8; 64], AttestationError> {
    #[cfg(feature = "mock-attestation")]
    if is_mock_quote(quote_bytes) {
        return mock_report_data(quote_bytes);
    }
    Ok(parse_tdx_quote(quote_bytes)?.report_input_data())
}

/// Refuse a quote whose report data bytes `32..64` are not `expected`.
fn check_binding(actual: &[u8], expected: &[u8; 32]) -> Result<(), AttestationError> {
    if actual != expected {
        return Err(AttestationError::ApplicationHashMismatch {
            expected: hex::encode(expected),
            actual: hex::encode(actual),
        });
    }
    Ok(())
}

/// The verdict on `quote`: its status and measurement registers.
fn verdict(quote: Quote, tcb_status: String, is_mock: bool) -> EvidenceVerdict {
    EvidenceVerdict {
        is_mock,
        tcb_status,
        mrtd: quote.body.mrtd,
        rtmr0: quote.body.rtmr0,
        rtmr1: quote.body.rtmr1,
        rtmr2: quote.body.rtmr2,
        rtmr3: quote.body.rtmr3,
    }
}

#[cfg(feature = "mock-attestation")]
fn verify_mock_evidence(
    quote_bytes: &[u8],
    bound_key_hash: &[u8; 32],
) -> Result<EvidenceVerdict, AttestationError> {
    let report_data = mock_report_data(quote_bytes)?;
    check_binding(&report_data[32..64], bound_key_hash)?;
    Ok(verdict(
        Quote::placeholder(&report_data),
        crate::policy::TCB_STATUS_MOCK.to_owned(),
        true,
    ))
}
