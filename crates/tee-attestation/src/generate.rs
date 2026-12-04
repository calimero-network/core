//! Quote generation: the TD asking the TDX module to sign its report data.
//!
//! Only the machine being attested runs this. On Linux it goes through the
//! kernel's TSM configfs interface (`tsm`); elsewhere there is no TDX,
//! so it falls back to a mock quote under `mock-attestation` and fails without.
//!
//! Spec: [Generating quotes](https://calimero-network.github.io/core/protocol/tee-attestation/#generating-quotes).

use crate::error::AttestationError;
use crate::quote::Quote;

#[cfg(target_os = "linux")]
mod tsm;

/// A generated attestation.
#[derive(Debug, Clone)]
pub struct AttestationResult {
    /// The raw quote.
    pub quote_bytes: Vec<u8>,
    /// `quote_bytes`, base64-encoded.
    pub quote_b64: String,
    /// The quote, parsed and hex-encoded.
    pub quote: Quote,
    /// A mock quote, which proves nothing. Every caller checks it: under
    /// `mock-attestation`, a non-Linux build returns one instead of failing.
    pub is_mock: bool,
}

/// Ask the TDX module for a quote over `report_data` (`nonce || binding`).
///
/// # Errors
/// `QuoteGenerationFailed` when the TDX module does not answer, and the
/// parsing errors when what it answers is not a quote.
#[cfg(target_os = "linux")]
pub fn generate_attestation(report_data: [u8; 64]) -> Result<AttestationResult, AttestationError> {
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;
    use tracing::error;

    use crate::quote::{parse_tdx_quote, to_quote};

    let quote_bytes = tsm::create_tdx_quote(&report_data).map_err(|err| {
        error!(error = %err, "Failed to generate TDX quote");
        AttestationError::QuoteGenerationFailed(err)
    })?;
    let quote = parse_tdx_quote(&quote_bytes)
        .and_then(to_quote)
        .inspect_err(|err| error!(error = %err, "The TDX module answered with no usable quote"))?;

    Ok(AttestationResult {
        quote_b64: BASE64.encode(&quote_bytes),
        quote_bytes,
        quote,
        is_mock: false,
    })
}

/// Without TDX, a mock quote. Not for production: it proves nothing.
#[cfg(all(not(target_os = "linux"), feature = "mock-attestation"))]
pub fn generate_attestation(report_data: [u8; 64]) -> Result<AttestationResult, AttestationError> {
    tracing::warn!("Generating MOCK attestation on non-Linux platform - NOT FOR PRODUCTION USE");
    Ok(crate::mock::generate_mock_attestation(report_data))
}

/// Without TDX and without the mock path there is no quote to give: fail
/// rather than return something unverifiable.
#[cfg(all(not(target_os = "linux"), not(feature = "mock-attestation")))]
pub fn generate_attestation(_report_data: [u8; 64]) -> Result<AttestationResult, AttestationError> {
    Err(AttestationError::QuoteGenerationFailed(
        "mock attestation not compiled in; build with --features mock-attestation on non-TDX platforms"
            .to_owned(),
    ))
}
