use super::*;
use crate::quote::Quote;
use crate::test_support::collateral;

const MRTD_OK: &str = "aa11";
const MRTD_OTHER: &str = "bb22";

fn result_with(tcb_status: &str) -> VerificationResult {
    let mut quote = Quote::placeholder(&[0; 64]);
    quote.body.mrtd = MRTD_OK.to_owned();
    quote.body.rtmr0 = "r0".to_owned();
    quote.body.rtmr1 = "r1".to_owned();
    quote.body.rtmr2 = "r2".to_owned();
    quote.body.rtmr3 = "r3".to_owned();

    VerificationResult {
        quote_verified: true,
        nonce_verified: true,
        application_hash_verified: true,
        tcb_status: Some(tcb_status.to_owned()),
        advisory_ids: Vec::new(),
        tcb_evaluation_data_number: Some(DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER),
        quote,
    }
}

/// A policy pinning the test quote's image: MRTD and RTMR1-3.
fn policy() -> VerifierPolicy {
    let mut policy = VerifierPolicy::new([MRTD_OK.to_owned()]);
    policy.allowed_rtmr1 = vec!["r1".to_owned()];
    policy.allowed_rtmr2 = vec!["r2".to_owned()];
    policy.allowed_rtmr3 = vec!["r3".to_owned()];
    policy
}

#[test]
fn happy_path_accepts_uptodate_pinned_measurements() {
    let result = result_with("UpToDate");
    let mut policy = policy();
    policy.allowed_tcb_statuses = vec!["UpToDate".to_owned()];
    policy.allowed_rtmr0 = vec!["r0".to_owned()];

    assert_eq!(result.policy_valid(&policy), Ok(()));
}

#[test]
fn defaults_are_secure() {
    let policy = VerifierPolicy::default();
    assert!(!policy.accept_mock);
    assert!(policy.require_app_hash);
    // `new` only pins MRTD; the rest stay at the secure defaults.
    let pinned = VerifierPolicy::new([MRTD_OK.to_owned()]);
    assert!(!pinned.accept_mock);
    assert!(pinned.require_app_hash);
    assert!(pinned.allowed_tcb_statuses.is_empty());
}

#[test]
fn not_crypto_valid_is_rejected_first() {
    let mut result = result_with("UpToDate");
    result.quote_verified = false;
    assert_eq!(
        result.policy_valid(&policy()),
        Err(PolicyRejection::NotCryptoValid)
    );

    let mut result = result_with("UpToDate");
    result.nonce_verified = false;
    assert_eq!(
        result.policy_valid(&policy()),
        Err(PolicyRejection::NotCryptoValid)
    );
}

#[test]
fn empty_tcb_allowlist_fails_closed_to_uptodate() {
    let policy = policy();
    assert!(policy.allowed_tcb_statuses.is_empty());

    // The secure default is enforced, not skipped.
    assert_eq!(result_with("UpToDate").policy_valid(&policy), Ok(()));
    assert_eq!(
        result_with("OutOfDate").policy_valid(&policy),
        Err(PolicyRejection::TcbNotAllowed {
            status: "OutOfDate".to_owned()
        })
    );
    assert_eq!(
        result_with("SWHardeningNeeded").policy_valid(&policy),
        Err(PolicyRejection::TcbNotAllowed {
            status: "SWHardeningNeeded".to_owned()
        })
    );
}

#[test]
fn missing_tcb_status_is_not_allowed() {
    let mut result = result_with("UpToDate");
    result.tcb_status = None;
    assert_eq!(
        result.policy_valid(&policy()),
        Err(PolicyRejection::TcbNotAllowed {
            status: String::new()
        })
    );
}

#[test]
fn non_empty_tcb_allowlist_is_honored() {
    let mut policy = policy();
    policy.allowed_tcb_statuses = vec!["OutOfDate".to_owned()];
    assert_eq!(result_with("OutOfDate").policy_valid(&policy), Ok(()));
    assert_eq!(
        result_with("UpToDate").policy_valid(&policy),
        Err(PolicyRejection::TcbNotAllowed {
            status: "UpToDate".to_owned()
        })
    );
}

#[test]
fn revoked_is_rejected_even_when_allowlisted() {
    let mut policy = policy();
    policy.allowed_tcb_statuses = vec!["Revoked".to_owned(), "UpToDate".to_owned()];
    assert_eq!(
        result_with("Revoked").policy_valid(&policy),
        Err(PolicyRejection::TcbRevoked)
    );
}

#[test]
fn revoked_is_rejected_even_with_accept_mock() {
    let mut policy = policy();
    policy.accept_mock = true;
    policy.allowed_tcb_statuses = vec!["Revoked".to_owned()];
    assert_eq!(
        result_with("Revoked").policy_valid(&policy),
        Err(PolicyRejection::TcbRevoked)
    );
}

#[test]
fn revoked_match_is_case_insensitive() {
    for status in ["revoked", "REVOKED", "ReVoKeD"] {
        assert_eq!(
            result_with(status).policy_valid(&policy()),
            Err(PolicyRejection::TcbRevoked),
            "status {status} must be rejected"
        );
    }
}

#[test]
fn mock_is_rejected_unless_accept_mock() {
    let mut policy = policy();
    assert_eq!(
        result_with(TCB_STATUS_MOCK).policy_valid(&policy),
        Err(PolicyRejection::MockNotAccepted)
    );

    policy.accept_mock = true;
    assert_eq!(result_with(TCB_STATUS_MOCK).policy_valid(&policy), Ok(()));
}

#[test]
fn mock_is_rejected_even_when_status_allowlisted_without_accept_mock() {
    let mut policy = policy();
    // An allowlisted "Mock" must NOT be a bypass token on a fleet that did
    // not opt into mock.
    policy.allowed_tcb_statuses = vec![TCB_STATUS_MOCK.to_owned()];
    assert_eq!(
        result_with(TCB_STATUS_MOCK).policy_valid(&policy),
        Err(PolicyRejection::MockNotAccepted)
    );
}

#[test]
fn accept_mock_does_not_admit_a_real_disallowed_status() {
    let mut policy = policy();
    policy.accept_mock = true;
    assert_eq!(
        result_with("OutOfDate").policy_valid(&policy),
        Err(PolicyRejection::TcbNotAllowed {
            status: "OutOfDate".to_owned()
        })
    );
}

#[test]
fn empty_mrtd_allowlist_is_rejected() {
    let policy = VerifierPolicy::default();
    assert_eq!(
        result_with("UpToDate").policy_valid(&policy),
        Err(PolicyRejection::EmptyMrtdAllowlist)
    );
}

#[test]
fn empty_mrtd_allowlist_is_rejected_even_for_mock() {
    let policy = VerifierPolicy {
        accept_mock: true,
        ..VerifierPolicy::default()
    };
    assert_eq!(
        result_with(TCB_STATUS_MOCK).policy_valid(&policy),
        Err(PolicyRejection::EmptyMrtdAllowlist)
    );
}

#[test]
fn mrtd_mismatch_is_rejected() {
    let mut policy = policy();
    policy.allowed_mrtd = vec![MRTD_OTHER.to_owned()];
    assert_eq!(
        result_with("UpToDate").policy_valid(&policy),
        Err(PolicyRejection::MeasurementMismatch {
            register: MeasurementRegister::Mrtd
        })
    );
}

#[test]
fn empty_rtmr0_allowlist_is_skipped() {
    let policy = policy();
    assert!(policy.allowed_rtmr0.is_empty());
    assert_eq!(result_with("UpToDate").policy_valid(&policy), Ok(()));
}

#[test]
fn empty_image_allowlists_are_rejected() {
    for (register, clear) in [
        (
            MeasurementRegister::Rtmr1,
            (|p: &mut VerifierPolicy| p.allowed_rtmr1.clear()) as fn(&mut VerifierPolicy),
        ),
        (MeasurementRegister::Rtmr2, |p| p.allowed_rtmr2.clear()),
        (MeasurementRegister::Rtmr3, |p| p.allowed_rtmr3.clear()),
    ] {
        let mut policy = policy();
        clear(&mut policy);
        assert_eq!(
            result_with("UpToDate").policy_valid(&policy),
            Err(PolicyRejection::EmptyImageAllowlist { register }),
            "an MRTD-only policy must not admit a quote with {register} unpinned"
        );
    }
    // An MRTD alone, as `VerifierPolicy::new` pins it, admits nothing.
    assert_eq!(
        result_with("UpToDate").policy_valid(&VerifierPolicy::new([MRTD_OK.to_owned()])),
        Err(PolicyRejection::EmptyImageAllowlist {
            register: MeasurementRegister::Rtmr1
        })
    );
}

#[test]
fn non_empty_rtmr_allowlists_must_match() {
    for (register, apply) in [
        (
            MeasurementRegister::Rtmr0,
            (|p: &mut VerifierPolicy| p.allowed_rtmr0 = vec!["nope".to_owned()])
                as fn(&mut VerifierPolicy),
        ),
        (MeasurementRegister::Rtmr1, |p| {
            p.allowed_rtmr1 = vec!["nope".to_owned()]
        }),
        (MeasurementRegister::Rtmr2, |p| {
            p.allowed_rtmr2 = vec!["nope".to_owned()]
        }),
        (MeasurementRegister::Rtmr3, |p| {
            p.allowed_rtmr3 = vec!["nope".to_owned()]
        }),
    ] {
        let mut policy = policy();
        apply(&mut policy);
        assert_eq!(
            result_with("UpToDate").policy_valid(&policy),
            Err(PolicyRejection::MeasurementMismatch { register }),
            "{register} mismatch must be rejected"
        );
    }
}

#[test]
fn unbound_app_hash_is_rejected_when_required() {
    let mut result = result_with("UpToDate");
    result.application_hash_verified = false;

    let policy = policy();
    assert!(policy.require_app_hash);
    assert_eq!(
        result.policy_valid(&policy),
        Err(PolicyRejection::AppHashNotBound)
    );
}

#[test]
fn unbound_app_hash_is_rejected_even_when_not_required() {
    // `policy_valid` must never be weaker than `is_valid()`: clearing
    // `require_app_hash` changes the reported reason, not the verdict.
    let mut result = result_with("UpToDate");
    result.application_hash_verified = false;

    let mut policy = policy();
    policy.require_app_hash = false;
    assert_eq!(
        result.policy_valid(&policy),
        Err(PolicyRejection::NotCryptoValid)
    );
}

/// A collateral source (`CALIMERO_TEE_COLLATERAL_URL` can name any
/// PCCS) serving an older, still Intel-signed TCB baseline makes an
/// out-of-date platform read `UpToDate`. The verdict is only as good as the
/// baseline it was computed against, so one below the floor admits nothing.
#[test]
fn up_to_date_against_a_baseline_below_the_floor_is_refused() {
    let mut result = result_with("UpToDate");
    result.tcb_evaluation_data_number = Some(17);
    let verdict = result.policy_valid(&policy());
    assert!(
        verdict.is_err(),
        "UpToDate measured against evaluation data 17 must not admit: {verdict:?}"
    );
}

/// The fixture collateral (fetched from Intel PCS in June 2025) is a real,
/// Intel-signed baseline that is now below the floor: a source serving it
/// today is refused with the number and the floor named.
#[test]
fn a_verdict_from_the_2025_fixture_collateral_is_refused() {
    let number = crate::collateral::tcb_evaluation_data_number_of(&collateral().tcb_info);
    assert_eq!(number, Some(17));

    let mut result = result_with("UpToDate");
    result.tcb_evaluation_data_number = number;
    assert_eq!(
        result.policy_valid(&policy()),
        Err(PolicyRejection::TcbEvaluationDataTooOld {
            number: Some(17),
            floor: DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER,
        })
    );
}

#[test]
fn a_baseline_at_or_above_the_floor_is_accepted() {
    for number in [
        DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER,
        DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER + 2,
    ] {
        let mut result = result_with("UpToDate");
        result.tcb_evaluation_data_number = Some(number);
        assert_eq!(result.policy_valid(&policy()), Ok(()), "number {number}");
    }
}

/// The floor is a gate, not a diagnostic: a real verdict whose baseline is
/// unknown is refused rather than waved through.
#[test]
fn an_unknown_baseline_is_refused() {
    let mut result = result_with("UpToDate");
    result.tcb_evaluation_data_number = None;
    assert_eq!(
        result.policy_valid(&policy()),
        Err(PolicyRejection::TcbEvaluationDataTooOld {
            number: None,
            floor: DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER,
        })
    );
}

/// A policy can demand newer collateral than the default, never older.
#[test]
fn a_policy_raises_the_floor_but_cannot_lower_it() {
    let mut raised = policy();
    raised.min_tcb_evaluation_data_number = 22;
    let mut result = result_with("UpToDate");
    result.tcb_evaluation_data_number = Some(21);
    assert_eq!(
        result.policy_valid(&raised),
        Err(PolicyRejection::TcbEvaluationDataTooOld {
            number: Some(21),
            floor: 22,
        })
    );

    let mut lowered = policy();
    lowered.min_tcb_evaluation_data_number = 0;
    result.tcb_evaluation_data_number = Some(17);
    assert_eq!(
        result.policy_valid(&lowered),
        Err(PolicyRejection::TcbEvaluationDataTooOld {
            number: Some(17),
            floor: DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER,
        })
    );
}

/// A mock quote fetched no collateral, so it has no baseline; it stays
/// governed by `accept_mock` alone.
#[test]
fn a_mock_quote_has_no_baseline_to_judge() {
    let mut result = result_with(TCB_STATUS_MOCK);
    result.tcb_evaluation_data_number = None;
    let mut policy = policy();
    policy.accept_mock = true;
    assert_eq!(result.policy_valid(&policy), Ok(()));
}

#[test]
fn rejection_displays_actionable_message() {
    let rejection = PolicyRejection::MeasurementMismatch {
        register: MeasurementRegister::Mrtd,
    };
    assert!(rejection.to_string().contains("mrtd"));
    let err: &dyn std::error::Error = &rejection;
    assert!(!err.to_string().is_empty());
}

fn pair(mrtd: &str, rtmr0: &str) -> (String, String) {
    (mrtd.to_owned(), rtmr0.to_owned())
}

#[test]
fn two_firmware_pairs_admit_either_and_refuse_a_mixed_pair() {
    let mut policy = policy();
    policy.allowed_mrtd.clear();
    policy.allowed_firmware = vec![pair(MRTD_OTHER, "x0"), pair(MRTD_OK, "r0")];
    assert_eq!(result_with("UpToDate").policy_valid(&policy), Ok(()));

    // The quote has MRTD_OK and r0; neither is in a pair with the other here.
    policy.allowed_firmware = vec![pair(MRTD_OTHER, "r0"), pair(MRTD_OK, "x0")];
    assert_eq!(
        result_with("UpToDate").policy_valid(&policy),
        Err(PolicyRejection::MeasurementMismatch {
            register: MeasurementRegister::Rtmr0
        })
    );
    policy.allowed_firmware = vec![pair(MRTD_OTHER, "r0")];
    assert_eq!(
        result_with("UpToDate").policy_valid(&policy),
        Err(PolicyRejection::MeasurementMismatch {
            register: MeasurementRegister::Mrtd
        })
    );
}

#[test]
fn firmware_pairs_compare_case_insensitively() {
    let mut policy = policy();
    let upper = MRTD_OK.to_uppercase();
    assert_ne!(upper, MRTD_OK);
    policy.allowed_firmware = vec![pair(&upper, "R0")];
    assert_eq!(result_with("UpToDate").policy_valid(&policy), Ok(()));

    // A listed MRTD in another case still reports RTMR0 as the mismatch.
    policy.allowed_firmware = vec![pair(&upper, "x0")];
    assert_eq!(
        result_with("UpToDate").policy_valid(&policy),
        Err(PolicyRejection::MeasurementMismatch {
            register: MeasurementRegister::Rtmr0
        })
    );
}

#[test]
fn legacy_lists_are_ignored_when_firmware_pairs_are_present() {
    let mut policy = policy();
    policy.allowed_rtmr0 = vec!["r0".to_owned()];
    policy.allowed_firmware = vec![pair(MRTD_OTHER, "x0")];
    assert!(result_with("UpToDate").policy_valid(&policy).is_err());
}
