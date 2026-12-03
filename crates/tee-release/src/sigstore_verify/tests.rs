use base64::Engine;
use sigstore::cosign::bundle::{
    Bundle as RekorBundle, Payload as RekorPayload, SignedArtifactBundle,
};

use super::{
    decode_certificate, to_sigstore_bundle, BASE64, KMS_RELEASE_IDENTITY, NODE_RELEASE_IDENTITY,
};

/// A cosign bundle whose fields are well-formed base64 but carry no real
/// signature, for checks that fail before any cryptography runs.
fn cosign_bundle(log_id: &str) -> SignedArtifactBundle {
    SignedArtifactBundle {
        base64_signature: BASE64.encode([7_u8; 64]),
        cert: BASE64.encode("-----BEGIN CERTIFICATE-----\nZm9v\n-----END CERTIFICATE-----\n"),
        rekor_bundle: RekorBundle {
            signed_entry_timestamp: BASE64.encode([8_u8; 64]),
            payload: RekorPayload {
                body: BASE64.encode(br#"{"apiVersion":"0.0.1","kind":"hashedrekord"}"#),
                integrated_time: 1,
                log_index: 1,
                log_id: log_id.to_owned(),
            },
        },
    }
}

/// The SAN mero-tee's own verify scripts pin with `--certificate-identity`.
#[test]
fn the_signer_uri_names_the_release_workflow_file() {
    assert_eq!(
        KMS_RELEASE_IDENTITY.signer_uri(),
        "https://github.com/calimero-network/mero-tee/.github/workflows/release-kms.yaml@refs/heads/master"
    );
    assert_eq!(
        NODE_RELEASE_IDENTITY.signer_uri(),
        "https://github.com/calimero-network/mero-tee/.github/workflows/release-node-image-gcp.yaml@refs/heads/master"
    );
}

#[test]
fn a_certificate_that_is_not_base64_is_refused() {
    let err = decode_certificate("!!not-base64!!").expect_err("invalid encoding must fail");
    assert!(err.to_string().contains("not valid base64"), "{err}");
}

#[test]
fn a_certificate_that_is_not_a_pem_is_refused() {
    let err = decode_certificate(&cosign_bundle("00").cert).expect_err("not a certificate");
    assert!(err.to_string().contains("certificate PEM"), "{err}");
}

#[test]
fn a_bundle_with_a_log_id_that_is_not_hex_is_refused() {
    let err = to_sigstore_bundle(b"{}", &cosign_bundle("not-a-hex-log-id"), b"der")
        .expect_err("invalid log ID must fail");
    assert!(err.to_string().contains("log ID"), "{err}");
}
