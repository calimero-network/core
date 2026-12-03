//! Sigstore verification of a keyless-signed release asset.
//!
//! mero-tee signs its release assets with cosign keyless: there is no release
//! key, only a short-lived Fulcio certificate issued to a GitHub Actions
//! workflow run and logged in Rekor. So verifying an asset checks three things:
//!
//! 1. the detached signature over the asset, against the certificate's key;
//! 2. the Rekor entry, which proves the certificate was valid when it signed;
//! 3. the workflow identity in the certificate ([`WorkflowIdentity`]).
//!
//! cosign writes its bundle in the legacy `SignedArtifactBundle` shape, while
//! `sigstore`'s verifier takes the newer protobuf `Bundle`, so
//! [`to_sigstore_bundle`] translates one into the other.
//!
//! Spec: [What a node trusts its KMS on](https://calimero-network.github.io/core/protocol/tee-attestation/#what-a-node-trusts-its-kms-on).

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use eyre::{bail, eyre, Result as EyreResult};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sigstore::bundle::verify::policy::{
    AllOf, GitHubWorkflowName, GitHubWorkflowRef, GitHubWorkflowRepository, GitHubWorkflowTrigger,
    Identity, OIDCIssuer, SingleX509ExtPolicy, VerificationPolicy,
};
use sigstore::bundle::verify::Verifier;
use sigstore::bundle::Bundle;
use sigstore::cosign::bundle::SignedArtifactBundle;
use sigstore::crypto::{CosignVerificationKey, Signature, SigningScheme};
use sigstore::trust::sigstore::SigstoreTrustRoot;
use sigstore::trust::TrustRoot;
use tracing::warn;
use x509_cert::der::{DecodePem, Encode};
use x509_cert::Certificate;

use crate::fetch::ReleaseUnreachable;

#[cfg(test)]
mod tests;

/// The GitHub Actions OIDC issuer every mero-tee release certificate names.
const GITHUB_ACTIONS_OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// Which workflow run a release asset must have been signed by.
///
/// Every field is checked against the signing certificate; a valid signature
/// from any other workflow, repository or ref is refused.
#[derive(Clone, Copy, Debug)]
pub struct WorkflowIdentity {
    /// The workflow's `name:`, e.g. `Release mero-kms`.
    pub name: &'static str,
    /// `owner/repo`.
    pub repository: &'static str,
    /// The workflow file, relative to the repository root, e.g.
    /// `.github/workflows/release-kms.yaml`. The certificate's SAN names it, so
    /// another workflow that shares the `name:` does not pass.
    pub workflow_path: &'static str,
    /// The ref the run was on, e.g. `refs/heads/master`.
    pub git_ref: &'static str,
    /// The event that started the run, when it is pinned. `None` accepts any
    /// trigger.
    pub trigger: Option<&'static str>,
}

impl WorkflowIdentity {
    /// The certificate SAN a run of this workflow is issued: the workflow
    /// file's URL at the ref, as `cosign --certificate-identity` takes it.
    #[must_use]
    pub fn signer_uri(&self) -> String {
        format!(
            "https://github.com/{}/{}@{}",
            self.repository, self.workflow_path, self.git_ref
        )
    }

    /// Verify `artifact` against `bundle` under this identity: the issuer, the
    /// SAN and every GitHub workflow extension the certificate carries.
    async fn verify(&self, verifier: Verifier, artifact: &[u8], bundle: Bundle) -> EyreResult<()> {
        let issuer = OIDCIssuer::new(GITHUB_ACTIONS_OIDC_ISSUER);
        let signer = Identity::new(self.signer_uri(), GITHUB_ACTIONS_OIDC_ISSUER);
        let name = GitHubWorkflowName::new(self.name);
        let repository = GitHubWorkflowRepository::new(self.repository);
        let git_ref = GitHubWorkflowRef::new(self.git_ref);
        let trigger = self.trigger.map(GitHubWorkflowTrigger::new);

        let mut checks: Vec<&dyn VerificationPolicy> =
            vec![&issuer, &signer, &name, &repository, &git_ref];
        if let Some(trigger) = &trigger {
            checks.push(trigger);
        }
        let policy =
            AllOf::new(checks).ok_or_else(|| eyre!("Failed to build the Sigstore policy"))?;

        verifier
            .verify(artifact, bundle, &policy, true)
            .await
            .map_err(|e| eyre!("Sigstore bundle verification failed: {e}"))
    }
}

/// The `Release mero-kms` workflow, which signs the KMS attestation policy.
pub const KMS_RELEASE_IDENTITY: WorkflowIdentity = WorkflowIdentity {
    name: "Release mero-kms",
    repository: "calimero-network/mero-tee",
    workflow_path: ".github/workflows/release-kms.yaml",
    git_ref: "refs/heads/master",
    trigger: Some("push"),
};

/// The `Release mero-tee` workflow, which signs a node release's
/// `published-mrtds.json`. It runs on push and by manual dispatch (a release
/// is re-run by hand after a failure), so the trigger is not pinned.
pub(crate) const NODE_RELEASE_IDENTITY: WorkflowIdentity = WorkflowIdentity {
    name: "Release mero-tee",
    repository: "calimero-network/mero-tee",
    workflow_path: ".github/workflows/release-node-image-gcp.yaml",
    git_ref: "refs/heads/master",
    trigger: None,
};

/// Verify `body` against its detached `signature` and cosign `bundle`, and
/// that the signing certificate names `identity`.
///
/// A trust root that cannot be fetched is [`ReleaseUnreachable`]: it says
/// nothing about the release. Every other failure is a refusal.
pub(crate) async fn verify_signed_asset(
    body: &[u8],
    signature: &str,
    bundle: &str,
    identity: &WorkflowIdentity,
) -> EyreResult<()> {
    let trust_root = SigstoreTrustRoot::new(None).await.map_err(|e| {
        ReleaseUnreachable(format!("Failed to initialize Sigstore trust root: {e}"))
    })?;

    // `new_verified` checks the Rekor signed entry timestamp.
    let cosign_bundle = SignedArtifactBundle::new_verified(bundle, &rekor_keys(&trust_root)?)
        .map_err(|e| eyre!("Invalid signed bundle: {e}"))?;

    let signature = signature.trim();
    if signature.is_empty() {
        bail!("signature asset is empty");
    }
    if signature != cosign_bundle.base64_signature.trim() {
        bail!("the detached signature and the bundle's signature differ");
    }

    let certificate = decode_certificate(&cosign_bundle.cert)?;
    verify_detached_signature(body, signature, &certificate)?;

    let certificate_der = certificate
        .to_der()
        .map_err(|e| eyre!("Failed to encode bundle certificate DER: {e}"))?;
    let sigstore_bundle = to_sigstore_bundle(body, &cosign_bundle, &certificate_der)?;

    let verifier = Verifier::new(Default::default(), trust_root)
        .map_err(|e| eyre!("Failed to create Sigstore verifier: {e}"))?;
    identity.verify(verifier, body, sigstore_bundle).await
}

/// The trust root's Rekor keys, by key id. A key in a scheme `sigstore` cannot
/// load is skipped; none at all is an error.
fn rekor_keys(
    trust_root: &SigstoreTrustRoot,
) -> EyreResult<BTreeMap<String, CosignVerificationKey>> {
    let raw = trust_root
        .rekor_keys()
        .map_err(|e| eyre!("Failed to read Rekor keys from trust root: {e}"))?;

    let mut keys = BTreeMap::new();
    for (key_id, der) in raw {
        match CosignVerificationKey::from_der(der, &SigningScheme::default()) {
            Ok(key) => {
                let _ = keys.insert(key_id, key);
            }
            Err(error) => warn!(
                rekor_key_id = %key_id,
                %error,
                "Skipping unsupported Rekor key from Sigstore trust root"
            ),
        }
    }

    if keys.is_empty() {
        bail!("Sigstore trust root did not provide a usable Rekor public key");
    }
    Ok(keys)
}

/// The signing certificate a cosign bundle carries: base64 of a PEM.
fn decode_certificate(encoded: &str) -> EyreResult<Certificate> {
    let pem = String::from_utf8(decode_base64("Bundle certificate", encoded)?)
        .map_err(|e| eyre!("Bundle certificate is not valid UTF-8 PEM: {e}"))?;
    Certificate::from_pem(pem.as_bytes())
        .map_err(|e| eyre!("Failed to parse signing certificate PEM: {e}"))
}

/// Check the detached signature over `body` with the certificate's key.
fn verify_detached_signature(
    body: &[u8],
    signature_b64: &str,
    certificate: &Certificate,
) -> EyreResult<()> {
    let spki_der = certificate
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()?;
    let key = CosignVerificationKey::try_from_der(&spki_der)
        .map_err(|e| eyre!("Failed to extract verification key from signing certificate: {e}"))?;
    key.verify_signature(Signature::Base64Encoded(signature_b64.as_bytes()), body)
        .map_err(|e| eyre!("Detached signature does not match the asset: {e}"))
}

/// Translate a cosign `SignedArtifactBundle` into the Sigstore bundle (v0.1)
/// `sigstore`'s verifier takes: the same certificate, signature and Rekor entry,
/// re-encoded, plus the asset's SHA-256.
fn to_sigstore_bundle(
    body: &[u8],
    cosign_bundle: &SignedArtifactBundle,
    certificate_der: &[u8],
) -> EyreResult<Bundle> {
    let rekor = &cosign_bundle.rekor_bundle;
    let signature = decode_base64("Bundle signature", &cosign_bundle.base64_signature)?;
    let signed_entry_timestamp = decode_base64(
        "Bundle signed entry timestamp",
        &rekor.signed_entry_timestamp,
    )?;
    let canonicalized_body = decode_base64("Bundle canonicalized body", &rekor.payload.body)?;
    let log_id = hex::decode(rekor.payload.log_id.trim())
        .map_err(|e| eyre!("Bundle log ID is not valid hex: {e}"))?;

    let entry: Value = serde_json::from_slice(&canonicalized_body)
        .map_err(|e| eyre!("Bundle canonicalized body is not valid JSON: {e}"))?;
    let entry_field = |field: &str| {
        entry
            .get(field)
            .and_then(Value::as_str)
            .ok_or_else(|| eyre!("Bundle canonicalized body is missing {field}"))
    };

    let bundle = json!({
        "mediaType": "application/vnd.dev.sigstore.bundle+json;version=0.1",
        "verificationMaterial": {
            "x509CertificateChain": {
                "certificates": [{ "rawBytes": BASE64.encode(certificate_der) }]
            },
            "tlogEntries": [{
                "logIndex": rekor.payload.log_index,
                "logId": { "keyId": BASE64.encode(log_id) },
                "kindVersion": {
                    "kind": entry_field("kind")?,
                    "version": entry_field("apiVersion")?,
                },
                "integratedTime": rekor.payload.integrated_time,
                "inclusionPromise": {
                    "signedEntryTimestamp": BASE64.encode(signed_entry_timestamp),
                },
                "canonicalizedBody": BASE64.encode(&canonicalized_body),
            }]
        },
        "messageSignature": {
            "messageDigest": {
                "algorithm": "SHA2_256",
                "digest": BASE64.encode(Sha256::digest(body)),
            },
            "signature": BASE64.encode(signature),
        }
    });

    serde_json::from_value(bundle).map_err(|e| eyre!("Failed to build the Sigstore bundle: {e}"))
}

/// Decode a base64 field of a cosign bundle, naming `what` on failure.
fn decode_base64(what: &str, value: &str) -> EyreResult<Vec<u8>> {
    BASE64
        .decode(value.trim())
        .map_err(|e| eyre!("{what} is not valid base64: {e}"))
}
