//! The 64 bytes of report data a quote commits to: `nonce[32] || binding[32]`.
//!
//! The nonce (bytes `0..32`) is the verifier's challenge, so an old quote cannot
//! be replayed. The binding (bytes `32..64`) names what the quote vouches for:
//! an application hash, a signing key, or, with [`attest_transport_binding`],
//! the node's sealed-transport key wrapped around one of those.
//!
//! Spec: [The attestation document](https://calimero-network.github.io/core/protocol/tee-attestation/#the-attestation-document).

use sha2::{Digest, Sha256};
use tracing::{error, info};

#[cfg(test)]
mod tests;

/// Domain separator for [`attest_transport_binding`].
pub const ATTEST_TRANSPORT_BINDING_DOMAIN: &[u8] = b"calimero.tee-attest.transport-key.v1";

/// The binding the attest endpoint puts in report data bytes `32..64` when a
/// client asks it to bind the node's X25519 transport key:
/// `SHA-256(domain || inner || transport_key)`, where `inner` is the binding
/// that would have been there otherwise (the app hash, else zeros).
///
/// A client encrypts its requests to the transport key. TLS in front of a node
/// ends wherever the operator points it, so a proxy there could read plain
/// requests; binding the key into the quote lets a client check that only the
/// attested TD can read what it seals. Node and client must compute this
/// identically, so both call this function (mero-js repeats it against a fixed
/// vector).
#[must_use]
pub fn attest_transport_binding(inner: &[u8; 32], transport_key: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(ATTEST_TRANSPORT_BINDING_DOMAIN);
    hasher.update(inner);
    hasher.update(transport_key);
    hasher.finalize().into()
}

/// What a quote's report data matched.
pub(crate) struct ReportDataCheck {
    /// Bytes `0..32` are the expected nonce.
    pub nonce_verified: bool,
    /// Bytes `32..64` are the expected application hash.
    pub application_hash_verified: bool,
}

impl ReportDataCheck {
    /// Compare `report_data` with the expected nonce and app hash, logging each
    /// result.
    pub(crate) fn of(report_data: &[u8; 64], nonce: &[u8; 32], app_hash: &[u8; 32]) -> Self {
        let (actual_nonce, actual_hash) = report_data.split_at(32);
        Self {
            nonce_verified: compare("Nonce", actual_nonce, nonce),
            application_hash_verified: compare("Application hash", actual_hash, app_hash),
        }
    }
}

fn compare(what: &str, actual: &[u8], expected: &[u8; 32]) -> bool {
    let matched = actual == expected;
    if matched {
        info!("{what} verification: PASSED");
    } else {
        error!(
            expected = %hex::encode(expected),
            actual = %hex::encode(actual),
            "{what} verification: FAILED"
        );
    }
    matched
}
