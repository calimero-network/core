//! Fixtures the crate's tests share.
//!
//! The quote and its Intel-signed collateral are dcap-qvl's own test samples
//! (MIT, Phala Network): a real production TDX quote, and the collateral Intel
//! PCS served for it in June 2025 (`tcbEvaluationDataNumber` 17; TCB info
//! `nextUpdate` 2025-07-19T10:16:03Z, QE identity 10:32:27).

use dcap_qvl::QuoteCollateralV3;

/// A real TDX quote.
pub(crate) const QUOTE: &[u8] = include_bytes!("../tests/fixtures/tdx_quote");

/// A moment inside the fixture collateral's validity window (2025-06-27).
pub(crate) const ATTESTED_AT: u64 = 1_751_000_000;

/// The collateral for [`QUOTE`].
pub(crate) fn collateral() -> QuoteCollateralV3 {
    serde_json::from_slice(include_bytes!(
        "../tests/fixtures/tdx_quote_collateral.json"
    ))
    .expect("fixture collateral parses")
}

/// [`QUOTE`], parsed.
pub(crate) fn tdx_quote() -> crate::quote::RawQuote {
    crate::quote::parse_tdx_quote(QUOTE).expect("fixture quote parses")
}

/// `nonce || binding`, the 64 bytes of a quote's report data.
pub(crate) fn report_data(nonce: &[u8; 32], binding: &[u8; 32]) -> [u8; 64] {
    let mut report_data = [0_u8; 64];
    report_data[..32].copy_from_slice(nonce);
    report_data[32..].copy_from_slice(binding);
    report_data
}
