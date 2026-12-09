//! The one error type of this crate.
//!
//! Variants carry a `String` rather than the upstream error (`dcap_qvl`, the
//! kernel's configfs-tsm interface): what a caller acts on is the variant, and
//! `CollateralFetchFailed` in particular means "no verdict", never "refused".

/// Why an attestation could not be generated or verified.
#[derive(Debug, thiserror::Error)]
pub enum AttestationError {
    /// The TDX module did not produce a quote, or this build cannot (non-Linux
    /// without `mock-attestation`).
    #[error("Failed to generate TDX quote: {0}")]
    QuoteGenerationFailed(String),

    /// The bytes are not a quote, or its certification data does not parse.
    #[error("Failed to parse TDX quote: {0}")]
    QuoteParsingFailed(String),

    /// The quote parsed but has a shape `Quote` cannot represent.
    #[error("Failed to convert quote to serializable format: {0}")]
    QuoteConversionFailed(String),

    /// A verdict: the quote's signature chain does not verify, the quote is
    /// from a debug TD, or the collateral source refused the node's own values.
    #[error("Failed to verify quote signature: {0}")]
    QuoteVerificationFailed(String),

    /// No verdict: the collateral source was unreachable, refused us, or served
    /// expired collateral. Says nothing about the quote; fail closed.
    #[error("Failed to fetch collateral from Intel PCS: {0}")]
    CollateralFetchFailed(String),

    /// The quote binds another key or application (`verify_evidence`).
    #[error("Application hash mismatch: expected {expected}, got {actual}")]
    ApplicationHashMismatch { expected: String, actual: String },

    /// The system clock is before the Unix epoch.
    #[error("System time error: {0}")]
    SystemTimeError(String),
}
