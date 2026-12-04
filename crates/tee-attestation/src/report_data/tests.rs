use super::{attest_transport_binding, ReportDataCheck};
use crate::test_support::report_data;

/// Fixed vector, repeated verbatim in mero-js: the two sides are separate
/// implementations of one binding, and this keeps them the same one.
const TRANSPORT_BINDING_VECTOR: &str =
    "30274595433e8afc5d4035e30a2b599d93caf0d470867527f13dc6af92fa12a8";

#[test]
fn the_transport_binding_commits_to_the_key_and_what_it_wraps() {
    let transport = [0x44; 32];
    let inner = [0x22; 32];
    let bound = attest_transport_binding(&inner, &transport);

    assert_ne!(
        bound,
        attest_transport_binding(&inner, &[0x45; 32]),
        "another key"
    );
    assert_ne!(
        bound,
        attest_transport_binding(&[0; 32], &transport),
        "the binding it wraps"
    );
    assert_ne!(bound, inner, "never the unwrapped binding");
}

#[test]
fn the_transport_binding_matches_the_published_vector() {
    assert_eq!(
        hex::encode(attest_transport_binding(&[0x11; 32], &[0x22; 32])),
        TRANSPORT_BINDING_VECTOR
    );
}

/// The nonce is the first half and the binding the second; neither half
/// stands in for the other.
#[test]
fn each_half_of_the_report_data_is_checked_on_its_own() {
    let data = report_data(&[1; 32], &[2; 32]);

    let both = ReportDataCheck::of(&data, &[1; 32], &[2; 32]);
    assert!(both.nonce_verified && both.application_hash_verified);

    let wrong_nonce = ReportDataCheck::of(&data, &[2; 32], &[2; 32]);
    assert!(!wrong_nonce.nonce_verified && wrong_nonce.application_hash_verified);

    let wrong_hash = ReportDataCheck::of(&data, &[1; 32], &[1; 32]);
    assert!(wrong_hash.nonce_verified && !wrong_hash.application_hash_verified);
}
