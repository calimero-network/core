use super::{generate_mock_attestation, is_mock_quote, mock_report_data, verify_mock_attestation};
use crate::error::AttestationError;
use crate::policy::TCB_STATUS_MOCK;
use crate::test_support::{report_data, QUOTE};

#[test]
fn a_mock_quote_verifies_for_the_nonce_and_hash_it_was_built_with() {
    let generated = generate_mock_attestation(report_data(&[1; 32], &[2; 32]));
    assert!(generated.is_mock && is_mock_quote(&generated.quote_bytes));
    assert_eq!(generated.quote_bytes.len(), 256);

    let verified = verify_mock_attestation(&generated.quote_bytes, &[1; 32], &[2; 32])
        .expect("a mock quote verifies");
    assert!(verified.is_valid());
    assert_eq!(verified.tcb_status.as_deref(), Some(TCB_STATUS_MOCK));
    assert_eq!(verified.tcb_evaluation_data_number, None);

    let wrong_hash = verify_mock_attestation(&generated.quote_bytes, &[1; 32], &[3; 32])
        .expect("a mismatch is a verdict, not an error");
    assert!(!wrong_hash.is_valid());
}

#[test]
fn a_real_or_short_quote_is_not_a_mock_one() {
    assert!(!is_mock_quote(QUOTE));
    assert!(matches!(
        verify_mock_attestation(QUOTE, &[0; 32], &[0; 32]),
        Err(AttestationError::QuoteParsingFailed(_))
    ));

    let quote = generate_mock_attestation([7; 64]).quote_bytes;
    assert_eq!(mock_report_data(&quote).expect("full quote"), [7; 64]);
    assert!(mock_report_data(&quote[..40]).is_err());
}
