//! What a TD saw of the mero-kms replica it took a key from.
//!
//! The KMS client verifies a replica's quote against a signed mero-kms release
//! policy before it asks for a key (`calimero-kms-client`), and records the
//! quote it accepted as a [`KmsEvidence`]. A node reports that record in its
//! own attestation, bound into its quote, so whoever verifies the node also
//! learns which KMS gave it its keys.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::verify::VerificationResult;

#[cfg(test)]
mod tests;

/// The KMS quote a key fetch accepted, and the policy that accepted it.
///
/// Every field is either read from the verified quote or names the policy the
/// quote was checked against; nothing is the KMS's own description of itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KmsEvidence {
    /// The KMS URL's host (and port, when one is given), as the TD dialled it.
    pub kms_host: String,
    /// The mero-kms release whose signed policy the quote matched, without the
    /// `mero-kms-v` prefix.
    pub release: String,
    /// The image profile that policy is for, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The KMS quote's registers, lowercase hex.
    pub mrtd: String,
    pub rtmr0: String,
    pub rtmr1: String,
    pub rtmr2: String,
    pub rtmr3: String,
    /// The TCB status DCAP verification reported for the KMS's platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcb_status: Option<String>,
    /// SHA-256 of the KMS quote's bytes, hex.
    pub quote_sha256: String,
    /// When the quote was verified, in seconds since the Unix epoch.
    pub verified_at: u64,
    /// The quote was a mock one (development builds only; never in a shipped
    /// node, which refuses mock KMS quotes).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mock: bool,
}

impl KmsEvidence {
    /// The record of the quote `quote_bytes`, whose verification is
    /// `verified`, accepted under the policy of `release`/`profile` for the KMS
    /// at `kms_host`, at `verified_at`.
    #[must_use]
    pub fn of_quote(
        kms_host: String,
        release: String,
        profile: Option<String>,
        quote_bytes: &[u8],
        verified: &VerificationResult,
        verified_at: u64,
        mock: bool,
    ) -> Self {
        let register = |value: &str| value.trim().to_ascii_lowercase();
        let body = &verified.quote.body;
        Self {
            kms_host,
            release,
            profile,
            mrtd: register(&body.mrtd),
            rtmr0: register(&body.rtmr0),
            rtmr1: register(&body.rtmr1),
            rtmr2: register(&body.rtmr2),
            rtmr3: register(&body.rtmr3),
            tcb_status: verified.tcb_status.clone(),
            quote_sha256: hex::encode(Sha256::digest(quote_bytes)),
            verified_at,
            mock,
        }
    }
}
