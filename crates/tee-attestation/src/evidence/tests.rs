use super::{quote_report_data, verify_evidence};
use crate::error::AttestationError;
use crate::test_support::{collateral, tdx_quote, ATTESTED_AT, QUOTE};

/// The binding the fixture quote carries in report data bytes `32..64`.
fn bound_hash() -> [u8; 32] {
    tdx_quote().report_input_data()[32..64]
        .try_into()
        .expect("32 bytes")
}

fn verify(
    quote: &[u8],
    attested_at: u64,
    key_hash: &[u8; 32],
) -> Result<super::EvidenceVerdict, AttestationError> {
    verify_evidence(quote, Some(&collateral()), attested_at, key_hash)
}

#[test]
fn genuine_evidence_verifies_and_reports_its_measurements() {
    let verdict = verify(QUOTE, ATTESTED_AT, &bound_hash())
        .expect("the sample quote verifies against its own collateral");
    assert!(!verdict.is_mock);
    assert_eq!(verdict.tcb_status, "UpToDate");
    assert_eq!(verdict.mrtd.len(), 96, "MRTD is 48 bytes, hex-encoded");
}

#[test]
fn evidence_bound_to_another_key_is_refused() {
    assert!(matches!(
        verify(QUOTE, ATTESTED_AT, &[0x42; 32]),
        Err(AttestationError::ApplicationHashMismatch { .. })
    ));
}

#[test]
fn a_tampered_quote_is_refused() {
    let mut tampered = QUOTE.to_vec();
    // A byte inside the signed TD report body.
    tampered[200] ^= 0x01;
    let result = verify(&tampered, ATTESTED_AT, &bound_hash());
    assert!(
        result.is_err(),
        "an edited quote must not verify, got {result:?}"
    );
}

#[test]
fn a_real_quote_without_collateral_is_refused() {
    assert!(matches!(
        verify_evidence(QUOTE, None, ATTESTED_AT, &bound_hash()),
        Err(AttestationError::CollateralFetchFailed(_))
    ));
}

#[test]
fn evidence_judged_outside_the_collateral_window_is_refused() {
    assert!(matches!(
        verify(QUOTE, 1, &bound_hash()),
        Err(AttestationError::QuoteVerificationFailed(_))
    ));
}

#[test]
fn the_report_data_of_a_real_quote_is_what_the_quote_carries() {
    assert_eq!(
        quote_report_data(QUOTE).expect("a quote"),
        tdx_quote().report_input_data()
    );
}

#[test]
fn bytes_that_are_not_a_quote_have_no_report_data() {
    assert!(matches!(
        quote_report_data(&[0x42; 32]),
        Err(AttestationError::QuoteParsingFailed(_))
    ));
}

#[cfg(feature = "mock-attestation")]
mod mock {
    use super::super::{quote_report_data, verify_evidence};
    use crate::error::AttestationError;
    use crate::mock::generate_mock_attestation;
    use crate::test_support::{report_data, ATTESTED_AT};

    #[test]
    fn the_report_data_of_a_mock_quote_is_what_it_was_built_with() {
        let report_data = report_data(&[0x01; 32], &[0x02; 32]);
        let quote = generate_mock_attestation(report_data).quote_bytes;
        assert_eq!(
            quote_report_data(&quote).expect("a mock quote"),
            report_data
        );
        assert!(quote_report_data(&quote[..40]).is_err());
    }

    #[test]
    fn mock_evidence_verifies_only_for_the_key_it_binds() {
        let key_hash = [0x5A; 32];
        let quote = generate_mock_attestation(report_data(&[0x01; 32], &key_hash)).quote_bytes;

        let verdict = verify_evidence(&quote, None, ATTESTED_AT, &key_hash).expect("binds the key");
        assert!(verdict.is_mock);
        assert_eq!(verdict.tcb_status, "Mock");
        assert!(matches!(
            verify_evidence(&quote, None, ATTESTED_AT, &[0x5B; 32]),
            Err(AttestationError::ApplicationHashMismatch { .. })
        ));
    }
}
