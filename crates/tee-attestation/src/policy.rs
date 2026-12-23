//! Safe-by-construction policy gate over a [`VerificationResult`].
//!
//! [`VerificationResult::is_valid`] is **crypto-only**: it answers "did *some*
//! genuine TDX platform produce a fresh quote bound to this app hash", nothing
//! more. Admitting a peer or releasing a key on that answer alone trusts any
//! well-formed TDX platform rather than a specific approved workload.
//!
//! [`VerificationResult::policy_valid`] is the gate new callers should use: it
//! folds the crypto checks together with a TCB-status allowlist, the mock
//! acceptance decision, the measurement allowlists, and the app-hash binding,
//! and fails closed on every under-specified input.
//!
//! # Relationship to other enforcement sites
//! `calimero-client`'s `attest::verify` (the one quote check clients and peers
//! share) uses `policy_valid`. Two sites implement equivalent enforcement
//! inline and keep it by design (they emit richer, mode-specific errors this
//! crate cannot):
//! - `calimero-kms-client`'s `kms.rs` — `enforce_attestation_policy`
//!   (ReleaseStrict/Config split), over `is_valid`;
//! - the mero-tee KMS `get_key.rs` — key-release side (external consumer).
//!
//! # Keep in step with mero-kms
//! This is a leaf crate (`publish = true`, consumed externally by mero-tee's
//! KMS at a pinned git rev). The TCB rules below (the constants and their
//! order) are the contract a node's admission and the KMS's key release must
//! agree on: a change here is a change there.
//!
//! Spec: [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).

use std::fmt;

use crate::quote::QuoteBody;
use crate::verify::VerificationResult;

#[cfg(test)]
mod tests;

/// Secure fail-closed default enforced when [`VerifierPolicy::allowed_tcb_statuses`]
/// is empty. An empty allowlist must NOT skip the TCB-status check (that would be
/// fail-open); it enforces against this single status instead.
///
/// Must stay the exact PascalCase value dcap-qvl emits. Do not broaden.
pub const DEFAULT_ALLOWED_TCB_STATUS: &str = "UpToDate";

/// TCB status rejected unconditionally, regardless of policy (defense in depth).
pub const TCB_STATUS_REVOKED: &str = "Revoked";

/// TCB status set by `verify_mock_attestation` (behind the default-off
/// `mock-attestation` feature; not linked here so this doc resolves in both
/// feature configurations). Real dcap-qvl never emits this value, so it
/// uniquely identifies the mock path.
///
/// Note this constant and [`VerifierPolicy::accept_mock`] are intentionally
/// *not* feature-gated: `policy_valid` only ever compares this status *string*
/// and never calls into the gated mock code, so the check must stay available
/// to production builds to reject mock quotes.
pub const TCB_STATUS_MOCK: &str = "Mock";

/// The oldest Intel TCB evaluation data (`tcbEvaluationDataNumber`) a verdict
/// may be computed against, enforced by [`VerificationResult::policy_valid`]
/// whatever [`VerifierPolicy::min_tcb_evaluation_data_number`] says.
///
/// `tcb_status` is only as current as the baseline that produced it, and the
/// collateral source is configurable (`CALIMERO_TEE_COLLATERAL_URL` may name
/// any PCCS). Intel signs every baseline it ever published, so a source serving
/// an older one passes signature checks and makes a platform that has since
/// fallen behind read `UpToDate`. This floor refuses such a baseline.
///
/// 20 is the `update=standard` baseline Intel PCS was serving on 2026-08-11,
/// when `update=early` had moved on to 22 (see `verify.rs`'s tests); this
/// crate asks for the standard one, so 20 refuses only baselines Intel had
/// already replaced. 17, in the 2025 fixture collateral, is below it.
///
/// # Bumping it
/// Intel announces each new number with a TCB Recovery and serves it at
/// `update=standard` once the recovery's grace period ends. Raise this to the
/// standard number once every collateral source the fleet uses
/// (`CALIMERO_TEE_COLLATERAL_URL`, Intel PCS when unset) serves it — check the
/// `tcb_evaluation_data_number` nodes log with each verdict — in a `fix:` PR.
/// `calimero-kms-client` holds the KMS's quote to this same constant; the SDK
/// verifiers (mero-js, swift-sdk, kotlin-sdk) keep their own copy, raised in
/// step.
pub const DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER: u32 = 20;

/// Measurement register named by [`PolicyRejection::MeasurementMismatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasurementRegister {
    Mrtd,
    Rtmr0,
    Rtmr1,
    Rtmr2,
    Rtmr3,
}

impl MeasurementRegister {
    /// Every register, in the order `policy_valid` compares them.
    const ALL: [Self; 5] = [
        Self::Mrtd,
        Self::Rtmr0,
        Self::Rtmr1,
        Self::Rtmr2,
        Self::Rtmr3,
    ];

    /// The registers that name the image, which a policy must pin.
    const IMAGE: [Self; 3] = [Self::Rtmr1, Self::Rtmr2, Self::Rtmr3];

    /// This register's value in `body`.
    fn read(self, body: &QuoteBody) -> &str {
        match self {
            Self::Mrtd => &body.mrtd,
            Self::Rtmr0 => &body.rtmr0,
            Self::Rtmr1 => &body.rtmr1,
            Self::Rtmr2 => &body.rtmr2,
            Self::Rtmr3 => &body.rtmr3,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Mrtd => "mrtd",
            Self::Rtmr0 => "rtmr0",
            Self::Rtmr1 => "rtmr1",
            Self::Rtmr2 => "rtmr2",
            Self::Rtmr3 => "rtmr3",
        }
    }
}

impl fmt::Display for MeasurementRegister {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why [`VerificationResult::policy_valid`] rejected an attestation.
///
/// Typed rather than a bare `bool` so callers can log/route an actionable
/// reason instead of "policy said no".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyRejection {
    /// One of the crypto/structural checks failed — see
    /// [`VerificationResult::is_valid`].
    NotCryptoValid,
    /// TCB status is `Revoked`. Rejected unconditionally, even if explicitly
    /// allowlisted and even under `accept_mock`.
    TcbRevoked,
    /// TCB status is not in the effective allowlist (which is
    /// [`DEFAULT_ALLOWED_TCB_STATUS`] when the configured allowlist is empty).
    TcbNotAllowed { status: String },
    /// A mock quote was presented but [`VerifierPolicy::accept_mock`] is false.
    MockNotAccepted,
    /// [`VerifierPolicy::allowed_mrtd`] and `allowed_firmware` are both empty. `policy_valid` is a strict
    /// gate: an unpinned MRTD would admit any genuine TDX platform, so an empty
    /// allowlist is a rejection rather than a skip.
    EmptyMrtdAllowlist,
    /// One of `allowed_rtmr1..3` is empty. The MRTD measures the TD firmware,
    /// which on a cloud platform every image shares (on GCP every mero-tee
    /// image, profile and release has the same MRTD and RTMR0); the image —
    /// kernel, command line with the root-filesystem hash, and the runtime
    /// role and profile — is in RTMR1-3. A policy that leaves any of them
    /// unpinned admits a TD running anything, so it is a rejection.
    EmptyImageAllowlist { register: MeasurementRegister },
    /// A measurement register's value is not in its (non-empty) allowlist.
    MeasurementMismatch { register: MeasurementRegister },
    /// [`VerifierPolicy::require_app_hash`] is set but the quote's app-hash
    /// binding did not verify.
    AppHashNotBound,
    /// The TCB status was computed against Intel TCB evaluation data older
    /// than the floor (or of unknown age, `number: None`), so it may call a
    /// platform current that a newer baseline calls out of date.
    TcbEvaluationDataTooOld { number: Option<u32>, floor: u32 },
}

impl fmt::Display for PolicyRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCryptoValid => f.write_str(
                "attestation rejected: quote/nonce/app-hash verification did not all pass",
            ),
            Self::TcbRevoked => {
                f.write_str("attestation rejected: platform TCB status is Revoked")
            }
            Self::TcbNotAllowed { status } => write!(
                f,
                "attestation rejected: TCB status {status:?} is not in the policy allowlist"
            ),
            Self::MockNotAccepted => f.write_str(
                "attestation rejected: mock attestation presented but policy does not accept mock",
            ),
            Self::EmptyMrtdAllowlist => f.write_str(
                "attestation rejected: policy has an empty MRTD allowlist (fail-closed: an unpinned MRTD would admit any TDX platform)",
            ),
            Self::EmptyImageAllowlist { register } => write!(
                f,
                "attestation rejected: policy has an empty {register} allowlist (fail-closed: the MRTD measures the firmware, not the image; RTMR1-3 must be pinned)"
            ),
            Self::MeasurementMismatch { register } => write!(
                f,
                "attestation rejected: measurement {register} is not in the policy allowlist"
            ),
            Self::AppHashNotBound => f.write_str(
                "attestation rejected: policy requires an app-hash binding but it did not verify",
            ),
            Self::TcbEvaluationDataTooOld {
                number: Some(number),
                floor,
            } => write!(
                f,
                "attestation rejected: the TCB status was computed against Intel TCB evaluation data {number}, older than the minimum {floor}; point the collateral source at current collateral"
            ),
            Self::TcbEvaluationDataTooOld {
                number: None,
                floor,
            } => write!(
                f,
                "attestation rejected: the TCB evaluation data the TCB status was computed against is unknown (minimum {floor})"
            ),
        }
    }
}

impl std::error::Error for PolicyRejection {}

/// The policy [`VerificationResult::policy_valid`] enforces.
///
/// Owned by this crate on purpose: this is a leaf crate, so it depends on no
/// caller's policy type. It is lean, and richer callers convert *into* it
/// (`calimero-client`'s `attest::verifier_policy`, from a release profile).
///
/// Every field fails closed:
/// - an empty `allowed_tcb_statuses` enforces [`DEFAULT_ALLOWED_TCB_STATUS`],
///   it never skips the check;
/// - an empty `allowed_mrtd` with no `allowed_firmware` is a rejection, never a skip;
/// - so is an empty `allowed_rtmr1`, `allowed_rtmr2` or `allowed_rtmr3`: the
///   MRTD measures the TD firmware, which images share, and the image is in
///   RTMR1-3 (see [`PolicyRejection::EmptyImageAllowlist`]);
/// - `accept_mock` defaults to `false` and `require_app_hash` to `true`;
/// - `min_tcb_evaluation_data_number` can raise the floor on Intel's TCB
///   evaluation data, never lower it below
///   [`DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`].
///
/// `allowed_rtmr0` is the one exception: an empty one skips that register,
/// unless `allowed_firmware` pins it. It
/// measures the firmware's configuration (the virtual hardware), not the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifierPolicy {
    /// Allowed dcap-qvl TCB statuses. Empty => fail closed to
    /// [`DEFAULT_ALLOWED_TCB_STATUS`]. Compared case-sensitively (as upstream).
    pub allowed_tcb_statuses: Vec<String>,
    /// Allowed MRTD values (hex). Required non-empty unless `allowed_firmware`
    /// is set, see [`PolicyRejection::EmptyMrtdAllowlist`].
    pub allowed_mrtd: Vec<String>,
    /// Allowed RTMR0 values (hex). Empty => register not checked.
    pub allowed_rtmr0: Vec<String>,
    /// Allowed `(mrtd, rtmr0)` firmware pairs (hex). When non-empty they
    /// replace `allowed_mrtd` and `allowed_rtmr0`: the quote's two registers
    /// must be one listed pair, so two of the vendor's firmware rollouts cannot
    /// be mixed.
    pub allowed_firmware: Vec<(String, String)>,
    /// Allowed RTMR1 values (hex). Required non-empty — see
    /// [`PolicyRejection::EmptyImageAllowlist`].
    pub allowed_rtmr1: Vec<String>,
    /// Allowed RTMR2 values (hex). Required non-empty — see
    /// [`PolicyRejection::EmptyImageAllowlist`].
    pub allowed_rtmr2: Vec<String>,
    /// Allowed RTMR3 values (hex). Required non-empty — see
    /// [`PolicyRejection::EmptyImageAllowlist`].
    pub allowed_rtmr3: Vec<String>,
    /// Whether mock attestations are acceptable. Mock quotes bypass all
    /// cryptographic guarantees; only ever set this in dev/test.
    pub accept_mock: bool,
    /// Whether the attestation must be bound to an app/identity hash.
    ///
    /// **Not a bypass toggle: this cannot make `policy_valid` accept anything
    /// it would otherwise reject.** The app-hash binding is unconditional —
    /// [`VerificationResult::is_valid`] already requires
    /// `application_hash_verified`, so an unbound quote is rejected either way.
    /// This flag only selects which rejection is *reported*:
    /// [`PolicyRejection::AppHashNotBound`] (the precise reason) when `true`,
    /// versus the blunter [`PolicyRejection::NotCryptoValid`] when `false`. See
    /// the `unbound_app_hash_is_rejected_even_when_not_required` test.
    pub require_app_hash: bool,
    /// The oldest Intel TCB evaluation data a real quote's `tcb_status` may be
    /// computed against. The floor enforced is the higher of this and
    /// [`DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`]: a policy can demand newer
    /// collateral, never accept older. Not consulted for a mock quote, which
    /// has no collateral.
    pub min_tcb_evaluation_data_number: u32,
}

impl Default for VerifierPolicy {
    /// The secure baseline: no measurements pinned yet (so `policy_valid` will
    /// reject with [`PolicyRejection::EmptyMrtdAllowlist`] until the caller
    /// pins an MRTD), TCB fail-closed to [`DEFAULT_ALLOWED_TCB_STATUS`], mock
    /// rejected, app-hash binding required.
    fn default() -> Self {
        Self {
            allowed_tcb_statuses: Vec::new(),
            allowed_mrtd: Vec::new(),
            allowed_rtmr0: Vec::new(),
            allowed_firmware: Vec::new(),
            allowed_rtmr1: Vec::new(),
            allowed_rtmr2: Vec::new(),
            allowed_rtmr3: Vec::new(),
            accept_mock: false,
            require_app_hash: true,
            min_tcb_evaluation_data_number: DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER,
        }
    }
}

impl VerifierPolicy {
    /// A policy pinned to the given MRTD allowlist, secure defaults elsewhere.
    ///
    /// The MRTD alone admits nothing: pin `allowed_rtmr1..3` too, which name
    /// the image (see [`PolicyRejection::EmptyImageAllowlist`]).
    pub fn new(allowed_mrtd: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed_mrtd: allowed_mrtd.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Whether `status` passes the TCB allowlist actually enforced: the
    /// configured one, or the secure default when it is empty.
    fn tcb_status_allowed(&self, status: &str) -> bool {
        if self.allowed_tcb_statuses.is_empty() {
            status == DEFAULT_ALLOWED_TCB_STATUS
        } else {
            self.allowed_tcb_statuses
                .iter()
                .any(|allowed| allowed == status)
        }
    }

    /// The allowlist for `register`.
    fn allowlist(&self, register: MeasurementRegister) -> &[String] {
        match register {
            MeasurementRegister::Mrtd => &self.allowed_mrtd,
            MeasurementRegister::Rtmr0 => &self.allowed_rtmr0,
            MeasurementRegister::Rtmr1 => &self.allowed_rtmr1,
            MeasurementRegister::Rtmr2 => &self.allowed_rtmr2,
            MeasurementRegister::Rtmr3 => &self.allowed_rtmr3,
        }
    }

    /// The evaluation data floor actually enforced: the configured one, never
    /// below the compiled-in default.
    fn tcb_evaluation_data_floor(&self) -> u32 {
        self.min_tcb_evaluation_data_number
            .max(DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER)
    }
}

impl VerificationResult {
    /// Safe-by-construction policy gate — use this, not [`Self::is_valid`], to
    /// decide whether to admit a peer, release a key, or grant a capability.
    ///
    /// [`Self::is_valid`] is crypto-only and always will be (it is external API
    /// consumed by the mero-tee KMS at a pinned rev). `policy_valid` layers the
    /// authorization decision on top of it, in this order:
    ///
    /// 1. **Crypto validity** — [`Self::is_valid`] must hold, else
    ///    [`PolicyRejection::NotCryptoValid`]. The app-hash component of it is
    ///    reported as [`PolicyRejection::AppHashNotBound`] when
    ///    `require_app_hash` is set, so callers get the specific reason; either
    ///    way `policy_valid` is never weaker than [`Self::is_valid`] (clearing
    ///    `require_app_hash` still cannot admit an unbound quote).
    /// 2. **TCB status** (fail-closed):
    ///    `Revoked` (case-insensitive) is rejected unconditionally; a mock quote
    ///    passes the status check only under `accept_mock`; an empty
    ///    `allowed_tcb_statuses` enforces [`DEFAULT_ALLOWED_TCB_STATUS`] rather
    ///    than skipping; otherwise the status must be in the allowlist.
    ///    A real quote's status must also have been computed against TCB
    ///    evaluation data at or above the floor
    ///    ([`VerifierPolicy::min_tcb_evaluation_data_number`], never below
    ///    [`DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER`]); an unknown number is
    ///    [`PolicyRejection::TcbEvaluationDataTooOld`] too.
    /// 3. **Measurements**: with `allowed_firmware`, MRTD and RTMR0 must be one
    ///    listed pair. Without it, MRTD must match a non-empty `allowed_mrtd`
    ///    (else [`PolicyRejection::EmptyMrtdAllowlist`]), and RTMR0 is checked
    ///    only when `allowed_rtmr0` is non-empty. RTMR1-3 each need a non-empty
    ///    allowlist (else [`PolicyRejection::EmptyImageAllowlist`]).
    ///
    /// A missing `tcb_status` (`None`, which `verify_attestation` only produces
    /// when the crypto verification failed) is treated as not allowed.
    ///
    /// # Errors
    /// Returns the first [`PolicyRejection`] encountered.
    pub fn policy_valid(&self, policy: &VerifierPolicy) -> Result<(), PolicyRejection> {
        self.check_crypto(policy)?;
        self.check_tcb(policy)?;
        self.check_measurements(policy)
    }

    /// Step 1: [`Self::is_valid`], reporting an unbound app hash precisely when
    /// the policy asks for it.
    fn check_crypto(&self, policy: &VerifierPolicy) -> Result<(), PolicyRejection> {
        if !self.quote_verified || !self.nonce_verified {
            return Err(PolicyRejection::NotCryptoValid);
        }
        if policy.require_app_hash && !self.application_hash_verified {
            return Err(PolicyRejection::AppHashNotBound);
        }
        // Clearing `require_app_hash` changes which rejection is reported,
        // never the verdict: `policy_valid` is never weaker than `is_valid`.
        if !self.is_valid() {
            return Err(PolicyRejection::NotCryptoValid);
        }
        Ok(())
    }

    /// Step 2: the TCB status, and the baseline it was computed against.
    fn check_tcb(&self, policy: &VerifierPolicy) -> Result<(), PolicyRejection> {
        let status = self.tcb_status.as_deref().unwrap_or_default();

        // Revoked first, before the mock bypass.
        if status.eq_ignore_ascii_case(TCB_STATUS_REVOKED) {
            return Err(PolicyRejection::TcbRevoked);
        }

        // "Mock" is never a bypass token on a fleet that did not opt in; a mock
        // quote has no collateral, so no baseline to judge.
        if status == TCB_STATUS_MOCK {
            return if policy.accept_mock {
                Ok(())
            } else {
                Err(PolicyRejection::MockNotAccepted)
            };
        }

        if !policy.tcb_status_allowed(status) {
            return Err(PolicyRejection::TcbNotAllowed {
                status: status.to_owned(),
            });
        }

        // A status is only as current as the baseline that produced it.
        let floor = policy.tcb_evaluation_data_floor();
        let number = self.tcb_evaluation_data_number;
        if number.is_none_or(|number| number < floor) {
            return Err(PolicyRejection::TcbEvaluationDataTooOld { number, floor });
        }
        Ok(())
    }

    /// Step 3: the measurement registers against their allowlists.
    fn check_measurements(&self, policy: &VerifierPolicy) -> Result<(), PolicyRejection> {
        let paired = !policy.allowed_firmware.is_empty();
        if !paired && policy.allowed_mrtd.is_empty() {
            return Err(PolicyRejection::EmptyMrtdAllowlist);
        }
        if let Some(register) = MeasurementRegister::IMAGE
            .into_iter()
            .find(|&register| policy.allowlist(register).is_empty())
        {
            return Err(PolicyRejection::EmptyImageAllowlist { register });
        }

        if paired {
            let body = &self.quote.body;
            let admitted = policy.allowed_firmware.iter().any(|(mrtd, rtmr0)| {
                mrtd.eq_ignore_ascii_case(&body.mrtd) && rtmr0.eq_ignore_ascii_case(&body.rtmr0)
            });
            if !admitted {
                let mrtd_listed = policy
                    .allowed_firmware
                    .iter()
                    .any(|(m, _)| m.eq_ignore_ascii_case(&body.mrtd));
                let register = if mrtd_listed {
                    MeasurementRegister::Rtmr0
                } else {
                    MeasurementRegister::Mrtd
                };
                return Err(PolicyRejection::MeasurementMismatch { register });
            }
        }

        // An empty allowlist here can only be RTMR0's, which is optional.
        for register in MeasurementRegister::ALL {
            if paired
                && matches!(
                    register,
                    MeasurementRegister::Mrtd | MeasurementRegister::Rtmr0
                )
            {
                continue;
            }
            let allowed = policy.allowlist(register);
            let actual = register.read(&self.quote.body);
            if !allowed.is_empty() && !allowed.iter().any(|value| value == actual) {
                return Err(PolicyRejection::MeasurementMismatch { register });
            }
        }
        Ok(())
    }
}
