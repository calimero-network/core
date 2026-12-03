//! Mock attestation, for development and tests on machines without TDX.
//!
//! Compiled only under the default-off `mock-attestation` feature, so a release
//! build holds none of it; `.github/workflows/release.yml` fails a release
//! whose `merod` resolves the feature.
//!
//! A mock quote is `MOCK_TDX_QUOTE_V1 || report_data[64] || zeros`, 256 bytes.
//! It carries no signature: it exercises the generate/verify protocol flow and
//! proves nothing about the platform. Its verification reports
//! `tcb_status = "Mock"`, which `policy_valid` admits only under `accept_mock`.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use tracing::{info, warn};

use crate::error::AttestationError;
use crate::generate::AttestationResult;
use crate::policy::TCB_STATUS_MOCK;
use crate::quote::Quote;
use crate::report_data::ReportDataCheck;
use crate::verify::VerificationResult;

#[cfg(test)]
mod tests;

/// The magic prefix every mock quote starts with.
pub(crate) const MOCK_QUOTE_HEADER: &[u8] = b"MOCK_TDX_QUOTE_V1";

/// A mock quote's length, padding included.
const MOCK_QUOTE_LEN: usize = 256;

/// Build a mock attestation over `report_data`, on any platform. Its quote is
/// not signed and must only be accepted by an `accept_mock` policy. Used by
/// `merod --mock-tee`.
pub fn generate_mock_attestation(report_data: [u8; 64]) -> AttestationResult {
    let mut quote_bytes = Vec::with_capacity(MOCK_QUOTE_LEN);
    quote_bytes.extend_from_slice(MOCK_QUOTE_HEADER);
    quote_bytes.extend_from_slice(&report_data);
    quote_bytes.resize(MOCK_QUOTE_LEN, 0);
    AttestationResult {
        quote_b64: BASE64.encode(&quote_bytes),
        quote_bytes,
        quote: Quote::placeholder(&report_data),
        is_mock: true,
    }
}

/// Whether `quote_bytes` starts with the mock quote header.
///
/// A routing signal for which verify function to call, not a security
/// boundary: anyone can write the header.
pub fn is_mock_quote(quote_bytes: &[u8]) -> bool {
    quote_bytes.starts_with(MOCK_QUOTE_HEADER)
}

/// The report data a mock quote carries.
pub(crate) fn mock_report_data(quote_bytes: &[u8]) -> Result<[u8; 64], AttestationError> {
    if !is_mock_quote(quote_bytes) {
        return Err(AttestationError::QuoteParsingFailed(
            "Not a valid mock quote - missing MOCK_TDX_QUOTE_V1 header".to_owned(),
        ));
    }
    let start = MOCK_QUOTE_HEADER.len();
    quote_bytes
        .get(start..start + 64)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| {
            AttestationError::QuoteParsingFailed(
                "Mock quote too short to contain report data".to_owned(),
            )
        })
}

/// Verify a mock quote's nonce and app hash.
///
/// `quote_verified` is always `true` (there is no signature to check) and
/// `tcb_status` is [`TCB_STATUS_MOCK`]. Refuses bytes that are not a mock
/// quote; whether a mock quote is acceptable at all is the caller's policy.
pub fn verify_mock_attestation(
    quote_bytes: &[u8],
    nonce: &[u8; 32],
    expected_app_hash: &[u8; 32],
) -> Result<VerificationResult, AttestationError> {
    warn!("Verifying MOCK attestation - NOT FOR PRODUCTION USE");

    let report_data = mock_report_data(quote_bytes)?;
    info!(report_data = %hex::encode(report_data), "Extracted report data from mock quote");
    let check = ReportDataCheck::of(&report_data, nonce, expected_app_hash);

    let result = VerificationResult {
        quote_verified: true,
        nonce_verified: check.nonce_verified,
        application_hash_verified: check.application_hash_verified,
        tcb_status: Some(TCB_STATUS_MOCK.to_owned()),
        advisory_ids: Vec::new(),
        // No collateral is fetched for a mock quote, so there is no baseline.
        tcb_evaluation_data_number: None,
        quote: Quote::placeholder(&report_data),
    };

    if result.is_valid() {
        info!("Overall mock verification: PASSED");
    } else {
        warn!("Overall mock verification: FAILED (nonce or app_hash mismatch)");
    }
    Ok(result)
}
