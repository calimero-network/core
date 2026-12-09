//! `crypto.sign` and `crypto.verify` under the app's key.

use calimero_app_host::{
    HostCore, HostDenied, InvocationKind, CRYPTO_DATA_TOO_LARGE, MAX_CRYPTO_DATA_BYTES,
};

use crate::common::{base, compute_inv, compute_run, core_for, inv};

fn core_with_mac_key(kind: InvocationKind, key: [u8; 32]) -> HostCore {
    core_for(&base(&[]), &inv(kind)).with_mac_key(key)
}

#[test]
fn a_tag_verifies_under_its_own_key_in_every_kind_but_a_migration() {
    for kind in [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut host = core_with_mac_key(kind, [1; 32]);
        let tag = host.crypto_sign(b"data").unwrap().unwrap();
        assert_eq!(tag.len(), 32, "{kind:?}");
        assert_eq!(host.crypto_verify(b"data", &tag), Ok(Ok(true)), "{kind:?}");
    }
}

#[test]
fn a_tag_does_not_verify_under_another_key_or_for_other_data() {
    let tag = core_with_mac_key(InvocationKind::Call, [1; 32])
        .crypto_sign(b"data")
        .unwrap()
        .unwrap();
    let mut other = core_with_mac_key(InvocationKind::View, [2; 32]);
    assert_eq!(other.crypto_verify(b"data", &tag), Ok(Ok(false)));
    let mut same = core_with_mac_key(InvocationKind::View, [1; 32]);
    assert_eq!(same.crypto_verify(b"datb", &tag), Ok(Ok(false)));
    let mut flipped = tag.clone();
    flipped[0] ^= 1;
    assert_eq!(same.crypto_verify(b"data", &flipped), Ok(Ok(false)));
    assert_eq!(same.crypto_verify(b"data", &tag[..31]), Ok(Ok(false)));
    assert_eq!(same.crypto_verify(b"data", &[]), Ok(Ok(false)));
}

#[test]
fn a_tag_is_deterministic() {
    let sign = || {
        core_with_mac_key(InvocationKind::Call, [1; 32])
            .crypto_sign(b"data")
            .unwrap()
    };
    assert_eq!(sign(), sign());
}

#[test]
fn data_over_the_cap_is_a_soft_error_for_sign_and_verify() {
    let mut host = core_with_mac_key(InvocationKind::Call, [1; 32]);
    let big = vec![0; MAX_CRYPTO_DATA_BYTES + 1];
    assert_eq!(
        host.crypto_sign(&big),
        Ok(Err(CRYPTO_DATA_TOO_LARGE.to_owned()))
    );
    assert_eq!(
        host.crypto_verify(&big, &[0; 32]),
        Ok(Err(CRYPTO_DATA_TOO_LARGE.to_owned()))
    );
    let edge = vec![0; MAX_CRYPTO_DATA_BYTES];
    assert!(host.crypto_sign(&edge).unwrap().is_ok());
}

#[test]
fn crypto_is_denied_in_a_migration_a_compute_run_and_a_host_without_a_key() {
    let mut migrate = core_with_mac_key(InvocationKind::Migrate, [1; 32]);
    assert!(matches!(migrate.crypto_sign(b"d"), Err(HostDenied(_))));
    assert!(matches!(
        migrate.crypto_verify(b"d", &[0; 32]),
        Err(HostDenied(_))
    ));

    let run = compute_inv(compute_run("r", &[]));
    let mut compute = core_for(&base(&[]), &run).with_mac_key([1; 32]);
    assert!(matches!(compute.crypto_sign(b"d"), Err(HostDenied(_))));
    assert!(matches!(
        compute.crypto_verify(b"d", &[0; 32]),
        Err(HostDenied(_))
    ));

    let mut keyless = core_for(&base(&[]), &inv(InvocationKind::Call));
    assert!(matches!(keyless.crypto_sign(b"d"), Err(HostDenied(_))));
    assert!(matches!(
        keyless.crypto_verify(b"d", &[0; 32]),
        Err(HostDenied(_))
    ));
}

#[test]
fn sign_and_verify_owe_fuel_for_the_bytes_they_were_handed() {
    let mut host = core_with_mac_key(InvocationKind::Call, [1; 32]);
    let data = vec![0; 4_096];
    host.crypto_sign(&data).unwrap().unwrap();
    assert!(host.take_host_fuel() >= 4_096);
    let over = vec![0; MAX_CRYPTO_DATA_BYTES + 1];
    let _ = host.crypto_verify(&over, &[]);
    assert!(host.take_host_fuel() >= over.len() as u64);
}
