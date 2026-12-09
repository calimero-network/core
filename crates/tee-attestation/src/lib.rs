//! Intel TDX attestation for Calimero: generate a quote on the TD, verify one
//! from a peer, and judge it against a policy.
//!
//! ```text
//!  attested TD                               verifier (client, peer, KMS)
//!  ───────────                               ────────────────────────────
//!  report data = nonce || binding
//!        │
//!  generate_attestation ──── quote bytes ───▶ verify_attestation   (+ collateral, fetched)
//!                                                  │                 or verify_evidence (+ collateral, given)
//!                                                  ▼
//!                                             VerificationResult   crypto, nonce, binding
//!                                                  │
//!                                             policy_valid(&VerifierPolicy)
//!                                                  ▼               TCB, baseline, measurements
//!                                             admit, or a PolicyRejection
//! ```
//!
//! `is_valid` alone is never an authorization: it holds for any genuine TDX
//! platform running anything. Admit on `policy_valid`.
//!
//! The mock path (`generate_mock_attestation`, `is_mock_quote`,
//! `verify_mock_attestation`) exists only under the default-off
//! `mock-attestation` feature; without it, `generate_attestation` off TDX
//! fails rather than return an unverifiable quote.
//!
//! Spec: [TEE attestation](https://calimero-network.github.io/core/protocol/tee-attestation/).
//! Crate guide: [`crates/tee-attestation/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/tee-attestation/AGENTS.md).

mod collateral;
mod error;
mod evidence;
mod generate;
mod kms_evidence;
#[cfg(feature = "mock-attestation")]
mod mock;
mod policy;
pub mod quote;
mod report_data;
mod verify;

#[cfg(test)]
mod test_support;

pub use dcap_qvl::QuoteCollateralV3;
pub use error::AttestationError;
pub use evidence::{quote_report_data, verify_evidence, EvidenceVerdict};
pub use generate::{generate_attestation, AttestationResult};
pub use kms_evidence::KmsEvidence;
#[cfg(feature = "mock-attestation")]
pub use mock::{generate_mock_attestation, is_mock_quote, verify_mock_attestation};
pub use policy::{
    MeasurementRegister, PolicyRejection, VerifierPolicy, DEFAULT_ALLOWED_TCB_STATUS,
    DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER, TCB_STATUS_MOCK, TCB_STATUS_REVOKED,
};
pub use quote::{CertificationData, QeReportCertificationDataInfo, Quote, QuoteBody, QuoteHeader};
pub use report_data::{attest_transport_binding, ATTEST_TRANSPORT_BINDING_DOMAIN};
pub use verify::{verify_attestation, VerificationResult};
