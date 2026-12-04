use super::verify_attestation;
use crate::error::AttestationError;
use crate::test_support::QUOTE;

/// The PCK chain is the node's own bytes: when it is garbage the quote is
/// malformed, which is a refusal and never a collateral outage. Refused before
/// any request, so this runs without a network.
#[tokio::test]
async fn a_quote_with_garbage_certification_data_is_a_parse_failure_not_a_fetch_failure() {
    const BEGIN: &[u8] = b"-----BEGIN CERTIFICATE-----\n";
    let mut quote = QUOTE.to_vec();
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
