//! Attestation documents: a TDX quote binding the node's transport key (and,
//! when asked, an app's bundle hash), and the check every client and peer runs
//! before sending anything.
//!
//! Report data layout, as today's node uses it:
//! `report_data = nonce(32) || SHA-256("calimero.tee-attest.transport-key.v1" | app_hash | transport_key)`.
//!
//! Asked with `purpose=kms`, a node that took its keys from mero-kms also
//! reports what it verified of that KMS ([`KmsKeys`]) and binds it in:
//! `report_data = nonce(32) || SHA-256("calimero.tee-attest.kms-evidence.v1" |
//! transport_binding | SHA-256(JCS(kms)))`, where `transport_binding` is the
//! second half above. Not asking keeps the layout above, byte for byte.
//!
//! Asked with `form=interval`, a node answers from the quote it makes once per
//! interval over an Ed25519 key of its own, and signs this request's nonce with
//! that key ([`IntervalProof`]): no quote is made per request. A node that does
//! not know the form answers the per-request quote above, which [`verify`]
//! takes as before.
//!
//! Spec: [Interval quotes](https://calimero-network.github.io/core/protocol/tee-attestation/#interval-quotes)

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use calimero_identity::hybrid::HybridPublicKey;
use calimero_tee_attestation::attest_transport_binding;

/// The mock quote format of `calimero-tee-attestation` (dev only).
pub const MOCK_QUOTE_HEADER: &[u8] = b"MOCK_TDX_QUOTE_V1";
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use url::Url;

pub mod release;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub version: String,
    pub profile: String,
}

/// `GET /attestation` answers this.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttestationDoc {
    /// The quote, base64.
    pub quote: String,
    /// X25519 transport key, hex.
    pub transport_key: String,
    /// The app's bundle hash bound into the quote, hex (zeros when none).
    pub app_hash: String,
    pub nonce: String,
    pub release: Release,
    pub cluster: String,
    pub node: u64,
    pub mock: bool,
    /// The node's receipt-signing key (Ed25519, hex), when the attestation was
    /// asked for it (`purpose=receipts`): then the quote binds this key, not
    /// the transport key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_key: Option<String>,
    /// The node's hybrid receipt key (Ed25519 + ML-DSA-65, 1984 bytes, hex),
    /// when the attestation was asked for the receipt key with `hybrid=true` and
    /// the node has one: then the quote binds it ([`hybrid_receipt_key_binding`])
    /// instead of `receipt_key` alone, whose Ed25519 half it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_key_hybrid: Option<String>,
    /// The cluster's governance, fixed at genesis, when the attestation was
    /// asked for the receipt key: the quote binds it with the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub governance: Option<Governance>,
    /// What the node verified of the KMS it took its keys from, when asked
    /// (`purpose=kms`) and it has a record: the quote binds it with the
    /// transport key ([`kms_report_data`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kms: Option<KmsKeys>,
    /// A job node's signing key (Ed25519, hex), when the attestation was asked
    /// for it (`purpose=jobs`): then the quote binds it with the transport key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_key: Option<String>,
    /// The cluster identity (Ed25519, hex) a job node takes work from; the jobs quote binds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_identity: Option<String>,
    /// The cluster identity's hybrid key (Ed25519 + ML-DSA-65, 1984 bytes, hex), when an
    /// orchestrator attestation was asked with `hybrid=true`: then the quote binds it
    /// ([`hybrid_orchestrator_binding`]) instead of `cluster_identity` alone, whose Ed25519 half
    /// it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_identity_hybrid: Option<String>,
    /// With `form=interval`, from a node that has a current interval quote:
    /// `quote` is that quote, made over [`interval_report_data`], and this
    /// signs the request's nonce under the key it binds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<IntervalProof>,
    /// Where a job node keeps its runs' files ([`JOB_SCRATCH_DISK`] with `kms.disk`,
    /// [`JOB_SCRATCH_MEMORY`], or [`JOB_SCRATCH_SEALED`]); the jobs quote binds it with `kms`
    /// ([`job_scratch_binding`]). None from a node that keeps them in the clear on a disk no
    /// mero-kms key encrypts, which a leader sends no work to unless it is a development node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<String>,
}

/// A job node's runs' files are on a data disk the TD encrypts with a key from mero-kms, whose
/// record is the attestation's `kms.disk`.
pub const JOB_SCRATCH_DISK: &str = "kms-disk";
/// A job node's runs' files are in its memory (its data directory is on tmpfs or ramfs).
pub const JOB_SCRATCH_MEMORY: &str = "memory";
/// A job node's runs' files are on a disk no mero-kms key encrypts, each segment sealed under a
/// key the node drew at start and holds only in its memory: a job node whose image does not yet
/// open a mero-kms data disk for it.
pub const JOB_SCRATCH_SEALED: &str = "sealed";

/// Domain separator for [`job_scratch_binding`].
pub const ATTEST_JOB_SCRATCH_DOMAIN: &[u8] = b"calimero.tee-attest.job-scratch.v1";

/// What a jobs quote binds after the nonce when the job node names where it keeps its runs'
/// files: SHA-256 over the domain, [`job_key_binding`] (`inner`), the length-prefixed scratch
/// kind and [`KmsKeys::digest`] of `kms` (empty when none).
#[must_use]
pub fn job_scratch_binding(inner: &[u8; 32], scratch: &str, kms: Option<&KmsKeys>) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(ATTEST_JOB_SCRATCH_DOMAIN);
    h.update(inner);
    h.update((scratch.len() as u32).to_be_bytes());
    h.update(scratch.as_bytes());
    h.update(kms.cloned().unwrap_or_default().digest());
    h.finalize().into()
}

/// Whether a job node's verified attestation keeps its runs' files from the host: on a disk
/// encrypted with a key from mero-kms (with its record), in memory, or sealed under a key in its
/// memory.
#[must_use]
pub fn job_scratch_protected(doc: &AttestationDoc) -> bool {
    match doc.scratch.as_deref() {
        Some(JOB_SCRATCH_DISK) => doc.kms.as_ref().is_some_and(|k| k.disk.is_some()),
        Some(JOB_SCRATCH_MEMORY | JOB_SCRATCH_SEALED) => true,
        _ => false,
    }
}

/// The `form` query parameter's value that asks `GET /attestation` for the
/// interval form ([`IntervalProof`]).
pub const INTERVAL_FORM: &str = "interval";

/// Domain separator of an interval quote's binding ([`interval_key_binding`]).
pub const ATTEST_INTERVAL_KEY_DOMAIN: &[u8] = b"calimero.tee-attest.interval-key.v1";

/// Domain separator of the message an interval key signs ([`interval_message`]).
pub const ATTEST_INTERVAL_SIG_DOMAIN: &[u8] = b"calimero.tee-attest.interval-sig.v1\0";

/// The oldest interval quote a verifier takes, by its `issuedAt` and the
/// verifier's clock. A node makes a new one every minute and serves one for at
/// most two, so this leaves three minutes for the clocks to differ.
///
/// Spec: [Interval quotes](https://calimero-network.github.io/core/protocol/tee-attestation/#interval-quotes)
pub const INTERVAL_QUOTE_MAX_AGE_SECS: u64 = 300;

/// How far ahead of the verifier's clock an interval quote's `issuedAt` may be.
pub const INTERVAL_QUOTE_MAX_SKEW_SECS: u64 = 60;

/// What a node adds to a `form=interval` answer: the key its interval quote
/// binds, the quote's own nonce and time, and the key's signature over the
/// caller's request ([`interval_message`]).
///
/// Spec: [Interval quotes](https://calimero-network.github.io/core/protocol/tee-attestation/#interval-quotes)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntervalProof {
    /// The interval key (Ed25519), hex.
    pub key: String,
    /// The first half of the quote's report data, which the node chose, hex.
    pub quote_nonce: String,
    /// When the node made the quote, Unix seconds by its clock; bound.
    pub issued_at: u64,
    /// Ed25519 over [`interval_message`], hex.
    pub signature: String,
}

/// The second half of an interval quote's report data:
/// `SHA-256(ATTEST_INTERVAL_KEY_DOMAIN ‖ transport_key ‖ interval_key ‖ u64_be(issued_at))`.
#[must_use]
pub fn interval_key_binding(
    transport_key: &[u8; 32],
    interval_key: &[u8; 32],
    issued_at: u64,
) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(ATTEST_INTERVAL_KEY_DOMAIN);
    h.update(transport_key);
    h.update(interval_key);
    h.update(issued_at.to_be_bytes());
    h.finalize().into()
}

/// The report data of an interval quote: the node's own `quote_nonce`, then
/// [`interval_key_binding`].
#[must_use]
pub fn interval_report_data(
    quote_nonce: &[u8; 32],
    transport_key: &[u8; 32],
    interval_key: &[u8; 32],
    issued_at: u64,
) -> [u8; 64] {
    let mut out = [0; 64];
    out[..32].copy_from_slice(quote_nonce);
    out[32..].copy_from_slice(&interval_key_binding(
        transport_key,
        interval_key,
        issued_at,
    ));
    out
}

/// What an interval key signs for one request:
/// `ATTEST_INTERVAL_SIG_DOMAIN ‖ nonce ‖ app_hash ‖ transport_key`, the
/// caller's nonce and what the per-request quote's report data would bind.
#[must_use]
pub fn interval_message(
    nonce: &[u8; 32],
    app_hash: &[u8; 32],
    transport_key: &[u8; 32],
) -> Vec<u8> {
    let mut m = ATTEST_INTERVAL_SIG_DOMAIN.to_vec();
    m.extend_from_slice(nonce);
    m.extend_from_slice(app_hash);
    m.extend_from_slice(transport_key);
    m
}

/// What a node verified of the mero-kms replicas it took its keys from, one
/// record per key: the storage key merod fetched itself, and the data disk's
/// key the image's boot script fetched (`merod kms disk-key`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KmsKeys {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<calimero_tee_attestation::KmsEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<calimero_tee_attestation::KmsEvidence>,
}

impl KmsKeys {
    /// No key has a record (a development node, or one whose KMS was pinned by
    /// config rather than a signed release).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.storage.is_none() && self.disk.is_none()
    }

    /// SHA-256 of the records' canonical JSON (RFC 8785): what the quote
    /// binds, and what a verifier in another language recomputes from the
    /// JSON it received.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        use sha2::Digest;
        let canonical = serde_json_canonicalizer::to_vec(self).unwrap_or_default();
        sha2::Sha256::digest(&canonical).into()
    }
}

/// Domain separator for [`kms_evidence_binding`].
pub const ATTEST_KMS_BINDING_DOMAIN: &[u8] = b"calimero.tee-attest.kms-evidence.v1";

/// The second half of a `purpose=kms` quote's report data: SHA-256 over the
/// domain, the transport binding the quote would carry otherwise (`inner`),
/// and [`KmsKeys::digest`]. Wrapping the transport binding keeps the one quote
/// good for both: the key a client seals to, and the KMS the node accepted.
#[must_use]
pub fn kms_evidence_binding(inner: &[u8; 32], kms: &KmsKeys) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(ATTEST_KMS_BINDING_DOMAIN);
    h.update(inner);
    h.update(kms.digest());
    h.finalize().into()
}

/// The report data of a `purpose=kms` attestation.
#[must_use]
pub fn kms_report_data(
    nonce: &[u8; 32],
    app_hash: &[u8; 32],
    transport_key: &[u8; 32],
    kms: &KmsKeys,
) -> [u8; 64] {
    let mut out = [0; 64];
    out[..32].copy_from_slice(nonce);
    out[32..].copy_from_slice(&kms_evidence_binding(
        &attest_transport_binding(app_hash, transport_key),
        kms,
    ));
    out
}

/// Who holds one decision over a cluster's apps. Chosen when the cluster is
/// deployed, recorded in its system state at genesis, and never changed. The
/// same on every cluster, shared or dedicated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Authority {
    /// The parties around each app, with a passkey assertion; the operator
    /// cannot. Which party depends on the decision ([`Governance`]'s fields).
    /// The attested value keeps the name `owner`.
    #[default]
    Owner,
    /// The operator, for every app (the Ops API). Owners cannot. For a
    /// managed deployment whose users trust its operator with this decision.
    Operator,
}

/// The rules a cluster was deployed with, as its replicas attest them: who
/// decides each thing that lets new code, or a new destination, reach an
/// app's data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Governance {
    /// Which mero-tee releases (node images) may hold the apps' data. `owner`:
    /// each app's **publisher**, the organization its package's signing key
    /// is bound to by the key's own signature (its `APPROVE_RELEASES`
    /// holders), for every instance of the key's packages; for an unbound
    /// package or a raw bundle, the app's own organization or owner account. `operator`: the operator.
    pub releases: Authority,
    /// Who upgrades an app to another bundle. `owner`: per app, as its
    /// package's signed manifest declares (`upgrades`): the instance's owner
    /// or its organization's `MANAGE_APPLICATION` holders (`owner`, the
    /// default), or the publisher's `MANAGE_APPLICATION` holders
    /// (`publisher`; nobody while its key is unbound); a package only ever
    /// loosens toward owners. `operator`:
    /// the operator.
    pub app_upgrades: Authority,
    /// Who approves the URL prefixes an app may call out to: the app's owner
    /// (organization `MANAGE_APPLICATION` holders), per publisher key, or the
    /// operator.
    pub outbound: Authority,
    /// Who may install apps (signed packages, raw bundles). `open`: any
    /// account. `granted`: only an account holding a live deployer grant, or
    /// a `MANAGE_APPLICATION` holder of an organization holding one. Anyone
    /// else creates instances only from a deployment's offer or of a release
    /// the operator installed ([Deployers](https://calimero-network.github.io/core/protocol/governance/#deployers)).
    /// Left out of the JSON when `open`, so a cluster with the defaults
    /// attests the bytes it did before this field.
    #[serde(default, skip_serializing_if = "Deployments::is_default")]
    pub deployments: Deployments,
    /// Who grants deployers where deployments are `granted`. `operator`: the
    /// operator's key. `owner`: the cluster's owner (an account, or an
    /// organization's `MANAGE_APPLICATION` holders) with a passkey, once the
    /// operator names it; the operator until then. Left out when `operator`.
    #[serde(default, skip_serializing_if = "Deployers::is_default")]
    pub deployers: Deployers,
    /// Who may create an account. `open`: anyone who reaches the cluster
    /// (bounded by the account quota). `invite`: only someone holding a
    /// valid invite, an organization's or a cluster sign-up invite. `closed`:
    /// only someone the cluster's operator (or owner) pre-authorized with a
    /// sign-up invite. Changed after genesis only by the operator's
    /// signature, or the cluster owner's passkey once one is named. Left out
    /// of the JSON when `open`.
    #[serde(default, skip_serializing_if = "SignUp::is_default")]
    pub sign_up: SignUp,
}

/// Who may create an account on a cluster ([`Governance::sign_up`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignUp {
    /// Anyone who reaches the cluster.
    #[default]
    Open,
    /// Someone holding an organization invite or a cluster sign-up invite.
    Invite,
    /// Someone holding a cluster sign-up invite (a pre-authorization) only.
    Closed,
}

impl SignUp {
    /// Whether this is the default (`open`), which the JSON leaves out.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Open
    }
}

/// Who may install apps on a cluster ([`Governance::deployments`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Deployments {
    /// Any account.
    #[default]
    Open,
    /// Only deployers someone granted. The operator may move a cluster from
    /// `open` to `granted` once; never back.
    Granted,
}

impl Deployments {
    /// Whether this is the default (`open`), which the JSON leaves out.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Open
    }
}

/// Who grants deployers on a cluster ([`Governance::deployers`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Deployers {
    /// The operator, with its key.
    #[default]
    Operator,
    /// The cluster's owner, once the operator names it (a dedicated cluster
    /// handed to its customer).
    Owner,
}

impl Deployers {
    /// Whether this is the default (`operator`), which the JSON leaves out.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Operator
    }
}

impl Governance {
    /// The bytes a quote binds: the JSON, fields in declaration order
    /// (`{"releases":"owner","appUpgrades":"owner","outbound":"owner"}`, what
    /// `JSON.stringify` writes for the same object too). `deployments`,
    /// `deployers` and `signUp` follow only when not the default, so a client
    /// that recomputes the binding keeps them, in this order, when present.
    #[must_use]
    pub fn canonical(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// What a receipt-key attestation's report data binds after the nonce: the
/// receipt key, the cluster's governance, and the cluster and node id (text
/// u32-BE length-prefixed, as [`job_key_binding`]), so one node's quote never
/// stands for another node's, or another cluster's.
#[must_use]
pub fn receipt_key_binding(
    receipt_key: &[u8; 32],
    governance: &Governance,
    cluster: &str,
    node: u64,
) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(b"calimero.tee-attest.receipt-key.v3");
    h.update(receipt_key);
    h.update(sha2::Sha256::digest(governance.canonical()));
    h.update((cluster.len() as u32).to_be_bytes());
    h.update(cluster.as_bytes());
    h.update(node.to_be_bytes());
    h.finalize().into()
}

/// The query parameter (`hybrid=true`) that asks `GET /attestation` with
/// `purpose=receipts` or `purpose=orchestrator` for the hybrid key as well. A
/// node of a release before it ignores it and answers the Ed25519 form, which
/// [`verify_receipt_keys`] and [`verify_orchestrator_keys`] take as before.
pub const HYBRID_QUERY: &str = "hybrid";

/// The request header that asks a node to sign with its hybrid receipt key as
/// well, its value [`calimero_identity::hybrid::SCHEME`]: a call's [`Receipt`],
/// a pipeline run's receipt and an [`AccountProof`] then carry
/// `hybridSignature` beside the Ed25519 one. Only when asked, so a reader that
/// refuses unknown fields keeps the answer it knows; a node of an earlier
/// release ignores the header.
pub const SIGNATURES_HEADER: &str = "x-calimero-signatures";

/// What a hybrid receipt-key attestation's report data binds after the nonce:
/// [`receipt_key_binding`]'s fields with the whole hybrid key
/// (`ed25519 (32) || ml-dsa-65 (1952)`) in place of the Ed25519 key, under
/// its own domain, so neither form's quote passes as the other.
///
/// Spec: [The attestation document](https://calimero-network.github.io/core/protocol/tee-attestation/#the-attestation-document)
#[must_use]
pub fn hybrid_receipt_key_binding(
    hybrid_key: &HybridPublicKey,
    governance: &Governance,
    cluster: &str,
    node: u64,
) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(b"calimero.tee-attest.receipt-key.v4");
    h.update(hybrid_key.as_bytes());
    h.update(sha2::Sha256::digest(governance.canonical()));
    h.update((cluster.len() as u32).to_be_bytes());
    h.update(cluster.as_bytes());
    h.update(node.to_be_bytes());
    h.finalize().into()
}

/// The first core release whose nodes quote [`receipt_key_binding`]. Nodes of
/// an earlier release quote the unbound `receipt-key.v2` binding instead
/// ([`verify_unbound_receipt_key`]).
pub const RECEIPT_KEY_BOUND_SINCE: &str = "1.0.0-rc.19";

/// The `receipt-key.v2` binding a node of a release before
/// [`RECEIPT_KEY_BOUND_SINCE`] quotes: the receipt key and the governance,
/// with no cluster or node.
fn unbound_receipt_key_binding(receipt_key: &[u8; 32], governance: &Governance) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(b"calimero.tee-attest.receipt-key.v2");
    h.update(receipt_key);
    h.update(sha2::Sha256::digest(governance.canonical()));
    h.finalize().into()
}

/// What a job-node attestation's report data binds after the nonce: both keys, the
/// release, cluster and node id (text u32-BE length-prefixed).
#[must_use]
pub fn job_key_binding(
    transport_key: &[u8; 32],
    job_key: &[u8; 32],
    release: &str,
    cluster: &str,
    node: u64,
    cluster_identity: Option<&[u8; 32]>,
) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(b"calimero.tee-attest.job-key.v1");
    h.update(transport_key);
    h.update(job_key);
    for text in [release, cluster] {
        h.update((text.len() as u32).to_be_bytes());
        h.update(text.as_bytes());
    }
    h.update(node.to_be_bytes());
    if let Some(identity) = cluster_identity {
        h.update(identity);
    }
    h.finalize().into()
}

/// Domain separator for [`orchestrator_binding`].
pub const ATTEST_ORCHESTRATOR_DOMAIN: &[u8] = b"calimero.tee-attest.orchestrator.v1";

/// What an orchestrator attestation's report data binds after the nonce: the
/// node's transport key and the cluster identity it is a replica of.
#[must_use]
pub fn orchestrator_binding(transport_key: &[u8; 32], cluster_identity: &[u8; 32]) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(ATTEST_ORCHESTRATOR_DOMAIN);
    h.update(transport_key);
    h.update(cluster_identity);
    h.finalize().into()
}

/// Domain separator for [`hybrid_orchestrator_binding`].
pub const ATTEST_ORCHESTRATOR_HYBRID_DOMAIN: &[u8] = b"calimero.tee-attest.orchestrator.v2";

/// What a hybrid orchestrator attestation's report data binds after the nonce:
/// the transport key and the cluster identity's whole hybrid key.
#[must_use]
pub fn hybrid_orchestrator_binding(
    transport_key: &[u8; 32],
    cluster_identity: &HybridPublicKey,
) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(ATTEST_ORCHESTRATOR_HYBRID_DOMAIN);
    h.update(transport_key);
    h.update(cluster_identity.as_bytes());
    h.finalize().into()
}

/// The report data of a `purpose=orchestrator` attestation.
#[must_use]
pub fn orchestrator_report_data(
    nonce: &[u8; 32],
    transport_key: &[u8; 32],
    cluster_identity: &[u8; 32],
) -> [u8; 64] {
    let mut out = [0; 64];
    out[..32].copy_from_slice(nonce);
    out[32..].copy_from_slice(&orchestrator_binding(transport_key, cluster_identity));
    out
}

/// A node's signed statement that `app`'s entry `index` produced the result
/// whose canonical JSON (RFC 8785) hashes to `result_hash`. The signing key is
/// the node's attested receipt key, so anyone holding the node's attestation
/// can check a receipt later, offline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub app: String,
    pub index: u64,
    /// `hex(SHA-256(JCS(result)))`.
    pub result_hash: String,
    pub node: u64,
    /// The receipt key, hex.
    pub key: String,
    /// Ed25519 over [`Receipt::message`], hex.
    pub signature: String,
    /// The receipt key's hybrid signature over [`Receipt::message`], hex, when
    /// the request asked with [`SIGNATURES_HEADER`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid_signature: Option<String>,
}

impl Receipt {
    /// The bytes signed.
    #[must_use]
    pub fn message(app: &str, index: u64, result_hash: &str, node: u64) -> Vec<u8> {
        let mut m = b"calimero.receipt.v1\0".to_vec();
        m.extend_from_slice(app.as_bytes());
        m.push(0);
        m.extend_from_slice(&index.to_be_bytes());
        m.extend_from_slice(result_hash.as_bytes());
        m.push(0);
        m.extend_from_slice(&node.to_be_bytes());
        m
    }

    /// The hash a receipt names for `result`.
    #[must_use]
    pub fn hash_result(result: &serde_json::Value) -> String {
        use sha2::Digest;
        let canonical = serde_json_canonicalizer::to_vec(result).unwrap_or_default();
        hex::encode(sha2::Sha256::digest(&canonical))
    }

    /// Whether this receipt is signed by `key` (an attested receipt key) and
    /// names `result`.
    #[must_use]
    pub fn verify(&self, key: &[u8; 32], result: &serde_json::Value) -> bool {
        use ed25519_dalek::Verifier;
        let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
            return false;
        };
        let Some(sig) = hex::decode(&self.signature)
            .ok()
            .and_then(|b| <[u8; 64]>::try_from(b).ok())
        else {
            return false;
        };
        hex::encode(key) == self.key
            && Self::hash_result(result) == self.result_hash
            && vk
                .verify(
                    &Self::message(&self.app, self.index, &self.result_hash, self.node),
                    &ed25519_dalek::Signature::from_bytes(&sig),
                )
                .is_ok()
    }

    /// Whether this receipt carries `key`'s hybrid signature (an attested
    /// hybrid receipt key, both halves) and names `result`.
    #[must_use]
    pub fn verify_hybrid(&self, key: &HybridPublicKey, result: &serde_json::Value) -> bool {
        let Some(sig) = self
            .hybrid_signature
            .as_deref()
            .and_then(|h| hex::decode(h).ok())
        else {
            return false;
        };
        hex::encode(key.ed25519()) == self.key
            && Self::hash_result(result) == self.result_hash
            && key
                .verify(
                    &Self::message(&self.app, self.index, &self.result_hash, self.node),
                    &sig,
                )
                .is_ok()
    }
}

/// What an [`AccountProof`]'s signature covers before its statement.
pub const ACCOUNT_PROOF_DOMAIN: &[u8] = b"calimero.account-proof.v1\0";

/// What a node states in an [`AccountProof`]: the passkey session that asked
/// was `account`'s, on `node` of `cluster`, and it bound a relying party's
/// `nonce` for `audience`, valid from `issued_at` until `expires_at` (Unix
/// seconds). The node only vouches for who asked; the relying party issued
/// the nonce and names its own audience.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountStatement {
    pub cluster: String,
    pub node: u64,
    pub account: String,
    pub nonce: String,
    pub audience: String,
    pub issued_at: u64,
    pub expires_at: u64,
}

impl AccountStatement {
    /// The bytes signed: [`ACCOUNT_PROOF_DOMAIN`] then the statement's
    /// canonical JSON (RFC 8785), so a verifier in any language rebuilds them
    /// from the statement it was handed.
    #[must_use]
    pub fn message(&self) -> Vec<u8> {
        let mut m = ACCOUNT_PROOF_DOMAIN.to_vec();
        // SAFETY: a struct of strings and integers always serializes.
        m.extend(serde_json_canonicalizer::to_vec(self).expect("a statement serializes"));
        m
    }
}

/// A node's signed [`AccountStatement`] (`POST /auth/account-proof`): signed
/// by the node's attested receipt key, so a third party that knows that key
/// (`GET /attestation?purpose=receipts`, or an operator's
/// `GET /ops/nodes/{id}/receipt-key`) checks which account a person controls
/// without taking their word for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountProof {
    pub statement: AccountStatement,
    /// The receipt key, hex.
    pub key: String,
    /// Ed25519 over [`AccountStatement::message`], hex.
    pub signature: String,
    /// The receipt key's hybrid signature over [`AccountStatement::message`],
    /// hex, when the request asked with [`SIGNATURES_HEADER`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid_signature: Option<String>,
}

impl AccountProof {
    /// Whether this proof is signed by `key` (the node's attested receipt
    /// key). The caller still checks the statement: its cluster, nonce,
    /// audience and expiry.
    #[must_use]
    pub fn verify(&self, key: &[u8; 32]) -> bool {
        use ed25519_dalek::Verifier;
        let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
            return false;
        };
        let Some(sig) = hex::decode(&self.signature)
            .ok()
            .and_then(|b| <[u8; 64]>::try_from(b).ok())
        else {
            return false;
        };
        hex::encode(key) == self.key
            && vk
                .verify(
                    &self.statement.message(),
                    &ed25519_dalek::Signature::from_bytes(&sig),
                )
                .is_ok()
    }

    /// Whether this proof carries `key`'s hybrid signature (the node's attested
    /// hybrid receipt key, both halves). The caller still checks the statement.
    #[must_use]
    pub fn verify_hybrid(&self, key: &HybridPublicKey) -> bool {
        self.hybrid_signature
            .as_deref()
            .and_then(|h| hex::decode(h).ok())
            .is_some_and(|sig| {
                hex::encode(key.ed25519()) == self.key
                    && key.verify(&self.statement.message(), &sig).is_ok()
            })
    }
}

/// Build the 64 bytes of report data.
#[must_use]
pub fn report_data(nonce: &[u8; 32], app_hash: &[u8; 32], transport_key: &[u8; 32]) -> [u8; 64] {
    let mut out = [0; 64];
    out[..32].copy_from_slice(nonce);
    out[32..].copy_from_slice(&attest_transport_binding(app_hash, transport_key));
    out
}

/// What a verifier accepts.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Accept mock quotes (development clusters only).
    pub allow_mock: bool,
    /// The app bundle hash the quote must bind, if the caller cares.
    pub app_hash: Option<[u8; 32]>,
    /// Which TD images a real quote may come from.
    pub measurements: Measurements,
    /// Accepted TCB statuses of a real quote; empty means `UpToDate` only.
    pub allowed_tcb_statuses: Vec<String>,
    /// Trust a release's debug profiles (a debuggable image: the host can read
    /// its memory). Off unless a caller asks; they are never trusted silently.
    pub allow_debug_profiles: bool,
    /// Take only a quote made over this verifier's own nonce: [`HttpAttestor`]
    /// does not ask for the interval form, and [`verify`] refuses a document
    /// that carries `interval`. Nodes judge each other this way.
    ///
    /// Spec: [Interval quotes](https://calimero-network.github.io/core/protocol/tee-attestation/#interval-quotes)
    pub require_fresh_quote: bool,
}

/// The oldest mero-tee release a client trusts when it names none: the floor
/// that keeps a node from presenting an old release with known issues.
pub const DEFAULT_MIN_RELEASE: &str = "2.3.109";

/// Whether a release profile is a debug image.
#[must_use]
pub fn is_debug_profile(name: &str) -> bool {
    name.to_ascii_lowercase().contains("debug")
}

/// A release floor a node is configured with (`--peer-min-release`), refused
/// below [`DEFAULT_MIN_RELEASE`]: the floor protects against releases with
/// known issues, so whoever sets a node's flags cannot lower it.
pub fn configured_min_release(floor: &str) -> eyre::Result<String> {
    use calimero_tee_release::{
        compare_release_versions, normalize_release_version, NODE_RELEASE_TAG_PREFIX,
    };
    let version = normalize_release_version(floor, NODE_RELEASE_TAG_PREFIX)
        .map_err(|e| eyre::eyre!("--peer-min-release {floor}: {e}"))?;
    match compare_release_versions(&version, DEFAULT_MIN_RELEASE) {
        Some(std::cmp::Ordering::Less) => eyre::bail!(
            "--peer-min-release {version} is below the built-in floor {DEFAULT_MIN_RELEASE}; \
             a node never trusts peers on older releases"
        ),
        Some(_) => Ok(version),
        None => eyre::bail!(
            "--peer-min-release {version} cannot be compared with {DEFAULT_MIN_RELEASE}"
        ),
    }
}

/// Check that this TD's own registers (`measured`, read from its TDX module)
/// are listed under `declared` (`MERO_TEE_PROFILE`) in its signed `release`.
/// The profile decides whether the node trusts debug peers, so it must be the
/// image's own, not a name the host passes in.
pub fn check_own_profile(
    release: &calimero_tee_release::NodeRelease,
    declared: &str,
    measured: &QuoteMeasurements,
) -> eyre::Result<()> {
    let m = measured;
    let matches = |names: &[String]| {
        release
            .matching_profile(names, &m.mrtd, &m.rtmr0, &m.rtmr1, &m.rtmr2, &m.rtmr3)
            .map(str::to_owned)
    };
    if matches(&[declared.to_owned()]).is_some() {
        return Ok(());
    }
    let all: Vec<String> = release.profiles.keys().cloned().collect();
    match matches(&all) {
        Some(actual) => eyre::bail!(
            "MERO_TEE_PROFILE is {declared} but this TD measures as profile {actual} of \
             release {}",
            release.version
        ),
        None => eyre::bail!(
            "this TD's measurements match no profile of release {} (MERO_TEE_PROFILE {declared})",
            release.version
        ),
    }
}

/// [`check_own_profile`] against the signed release `version` names, fetched
/// and Sigstore-verified.
pub async fn verify_own_profile(
    version: &str,
    declared: &str,
    measured: &QuoteMeasurements,
) -> eyre::Result<()> {
    let version = claimed_release(version, None)?;
    let release = fetch_release(version.clone())
        .await
        .map_err(|e| eyre::eyre!("mero-tee release {version}: {e:#}"))?;
    check_own_profile(&release, declared, measured)
}

/// How a real quote's measurement registers are judged.
#[derive(Clone, Debug, Default)]
pub enum Measurements {
    /// No image is trusted: every real quote is refused (mock-only clients).
    #[default]
    None,
    /// These allowlists (MRTD and RTMR1-3 required; RTMR0 checked when given).
    Pinned(calimero_tee_release::ProfileMeasurements),
    /// The signed mero-tee release the node names in its attestation: its
    /// Sigstore-verified `published-mrtds.json` must list the quote's registers
    /// under one of `allowed_profiles`, and the release must be at least
    /// `min_version` ([`DEFAULT_MIN_RELEASE`] when none is given).
    Release {
        allowed_profiles: Vec<String>,
        min_version: Option<String>,
    },
}

/// The allowlists a quote is held to once its profile is known.
#[must_use]
pub fn verifier_policy(
    m: &calimero_tee_release::ProfileMeasurements,
    allowed_tcb_statuses: &[String],
) -> calimero_tee_attestation::VerifierPolicy {
    calimero_tee_attestation::VerifierPolicy {
        allowed_tcb_statuses: allowed_tcb_statuses.to_vec(),
        allowed_mrtd: m.allowed_mrtd.clone(),
        allowed_rtmr0: m.allowed_rtmr0.clone(),
        allowed_rtmr1: m.allowed_rtmr1.clone(),
        allowed_rtmr2: m.allowed_rtmr2.clone(),
        allowed_rtmr3: m.allowed_rtmr3.clone(),
        accept_mock: false,
        require_app_hash: true,
        // The compiled-in floor on Intel's TCB evaluation data: peers, clients
        // and job attestation are all judged here.
        min_tcb_evaluation_data_number:
            calimero_tee_attestation::DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER,
    }
}

/// Fetch and Sigstore-verify a release's measurements. The verifier's future is
/// not `Send`, and this runs inside the sealed transport's, so it gets a thread
/// and a runtime of its own.
async fn fetch_release(
    version: String,
) -> eyre::Result<std::sync::Arc<calimero_tee_release::NodeRelease>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let _thread = std::thread::Builder::new()
        .name("tee-release-fetch".into())
        .spawn(move || {
            let out = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(eyre::Report::from)
                .and_then(|rt| rt.block_on(calimero_tee_release::fetch_node_release(&version)));
            let _sent = tx.send(out);
        })?;
    rx.await
        .map_err(|_| eyre::eyre!("the release fetch thread stopped"))?
}

/// The release a node names, checked against the floor, before anything is fetched.
fn claimed_release(named: &str, min_version: Option<&str>) -> eyre::Result<String> {
    use calimero_tee_release::{
        compare_release_versions, normalize_release_version, NODE_RELEASE_TAG_PREFIX,
    };
    let version = normalize_release_version(named, NODE_RELEASE_TAG_PREFIX)
        .map_err(|e| eyre::eyre!("the node names no valid mero-tee release: {e}"))?;
    if let Some(floor) = min_version {
        match compare_release_versions(&version, floor) {
            Some(std::cmp::Ordering::Less) => {
                eyre::bail!("mero-tee release {version} is older than the minimum {floor}")
            }
            Some(_) => {}
            None => eyre::bail!("mero-tee release {version} cannot be compared with {floor}"),
        }
    }
    Ok(version)
}

fn hex32(s: &str) -> eyre::Result<[u8; 32]> {
    let v = hex::decode(s)?;
    v.try_into().map_err(|_| eyre::eyre!("expected 32 bytes"))
}

/// Check `doc` against `nonce` and `policy`; returns the attested transport key.
///
/// A document that reports the KMS the node verified (`kms`) passes only if
/// its quote binds that record too, so once this returns the record is as
/// trustworthy as the node's own code.
pub async fn verify(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    policy: &Policy,
) -> eyre::Result<[u8; 32]> {
    let transport_key = hex32(&doc.transport_key)?;
    let app_hash = policy
        .app_hash
        .unwrap_or_else(|| hex32(&doc.app_hash).unwrap_or([0; 32]));
    if let Some(interval) = &doc.interval {
        if policy.require_fresh_quote {
            eyre::bail!("an interval attestation, where this verifier takes only a quote over its own nonce");
        }
        if doc.kms.is_some() {
            eyre::bail!("an interval attestation carries no KMS record");
        }
        verify_interval(
            doc,
            interval,
            nonce,
            &app_hash,
            &transport_key,
            policy,
            unix_now(),
        )
        .await?;
        return Ok(transport_key);
    }
    let expected = match &doc.kms {
        Some(kms) => kms_report_data(nonce, &app_hash, &transport_key, kms),
        None => report_data(nonce, &app_hash, &transport_key),
    };
    verify_report(doc, nonce, policy, &expected).await?;
    Ok(transport_key)
}

/// Unix seconds by this process's clock.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The interval form of [`verify`] at `now` (Unix seconds): the quote is no
/// older than [`INTERVAL_QUOTE_MAX_AGE_SECS`], the interval key signed this
/// `nonce`, `app_hash` and `transport_key`, and the quote (judged as any
/// other) binds that key, the transport key and the time.
async fn verify_interval(
    doc: &AttestationDoc,
    interval: &IntervalProof,
    nonce: &[u8; 32],
    app_hash: &[u8; 32],
    transport_key: &[u8; 32],
    policy: &Policy,
    now: u64,
) -> eyre::Result<()> {
    if interval.issued_at > now.saturating_add(INTERVAL_QUOTE_MAX_SKEW_SECS) {
        eyre::bail!(
            "the interval quote is dated {}s ahead of this clock",
            interval.issued_at - now
        );
    }
    if now.saturating_sub(interval.issued_at) > INTERVAL_QUOTE_MAX_AGE_SECS {
        eyre::bail!(
            "the interval quote is {}s old, more than the {INTERVAL_QUOTE_MAX_AGE_SECS}s this client takes",
            now - interval.issued_at
        );
    }
    let key = hex32(&interval.key)?;
    let signature: [u8; 64] = hex::decode(&interval.signature)?
        .try_into()
        .map_err(|_| eyre::eyre!("the interval signature is not 64 bytes"))?;
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&key)
        .map_err(|_| eyre::eyre!("the interval key is not an Ed25519 key"))?;
    vk.verify_strict(
        &interval_message(nonce, app_hash, transport_key),
        &ed25519_dalek::Signature::from_bytes(&signature),
    )
    .map_err(|_| eyre::eyre!("the interval key did not sign this nonce, app and transport key"))?;
    let quote_nonce = hex32(&interval.quote_nonce)?;
    let expected = interval_report_data(&quote_nonce, transport_key, &key, interval.issued_at);
    let _verified = verify_quote(
        &doc.quote,
        &doc.release.version,
        &quote_nonce,
        policy,
        &expected,
    )
    .await?;
    Ok(())
}

/// A node's receipt keys as its attestation binds them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptKeys {
    /// The Ed25519 receipt key.
    pub ed25519: [u8; 32],
    /// The hybrid key whose Ed25519 half that is, when the attestation names
    /// one (asked with [`HYBRID_QUERY`], from a node of a release that has
    /// one): then whatever the node signs carries a hybrid signature, and a
    /// reader requires it.
    pub hybrid: Option<HybridPublicKey>,
    pub governance: Governance,
}

/// A hybrid key from its hex, required to have `ed25519` as its Ed25519 half.
fn hybrid_hex(text: &str, ed25519: &[u8; 32], what: &str) -> eyre::Result<HybridPublicKey> {
    let bytes = hex::decode(text).map_err(|_| eyre::eyre!("the {what}'s hybrid key is not hex"))?;
    let key = HybridPublicKey::from_bytes(&bytes)
        .map_err(|_| eyre::eyre!("the {what}'s hybrid key is not 1984 bytes"))?;
    if key.ed25519() != *ed25519 {
        eyre::bail!("the {what}'s hybrid key is not that of its Ed25519 key");
    }
    Ok(key)
}

/// Verify a receipt-key attestation (`purpose=receipts`): the same checks as
/// [`verify`], over a quote that binds the node's receipt key, the cluster's
/// governance, and the `cluster` and `node` the caller asked for (never the
/// document's own fields, which nothing signs). A document that names a
/// hybrid key is checked against [`hybrid_receipt_key_binding`], one without
/// against [`receipt_key_binding`]. Answers the keys and governance.
pub async fn verify_receipt_keys(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    cluster: &str,
    node: u64,
    policy: &Policy,
) -> eyre::Result<ReceiptKeys> {
    let key = hex32(
        doc.receipt_key
            .as_deref()
            .ok_or_else(|| eyre::eyre!("the attestation names no receipt key"))?,
    )?;
    let governance = doc
        .governance
        .clone()
        .ok_or_else(|| eyre::eyre!("the attestation names no governance"))?;
    let hybrid = doc
        .receipt_key_hybrid
        .as_deref()
        .map(|h| hybrid_hex(h, &key, "receipt key"))
        .transpose()?;
    let mut expected = [0; 64];
    expected[..32].copy_from_slice(nonce);
    expected[32..].copy_from_slice(&match &hybrid {
        Some(h) => hybrid_receipt_key_binding(h, &governance, cluster, node),
        None => receipt_key_binding(&key, &governance, cluster, node),
    });
    verify_report(doc, nonce, policy, &expected).await?;
    Ok(ReceiptKeys {
        ed25519: key,
        hybrid,
        governance,
    })
}

/// [`verify_receipt_keys`], answering the Ed25519 key and the governance.
pub async fn verify_receipt_key(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    cluster: &str,
    node: u64,
    policy: &Policy,
) -> eyre::Result<([u8; 32], Governance)> {
    let keys = verify_receipt_keys(doc, nonce, cluster, node, policy).await?;
    Ok((keys.ed25519, keys.governance))
}

/// Verify a receipt-key attestation from a node of a release before
/// [`RECEIPT_KEY_BOUND_SINCE`], whose quote binds the receipt key and the
/// governance but no cluster or node (`receipt-key.v2`). It proves that some
/// genuine node holds the key, not which one, so a client never takes it:
/// only a node attesting a peer while its cluster still runs that earlier
/// release (`calimero-node`'s `attest_issuer`), until every node quotes the
/// bound form.
#[doc(hidden)]
pub async fn verify_unbound_receipt_key(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    policy: &Policy,
) -> eyre::Result<([u8; 32], Governance)> {
    let key = hex32(
        doc.receipt_key
            .as_deref()
            .ok_or_else(|| eyre::eyre!("the attestation names no receipt key"))?,
    )?;
    let governance = doc
        .governance
        .clone()
        .ok_or_else(|| eyre::eyre!("the attestation names no governance"))?;
    let mut expected = [0; 64];
    expected[..32].copy_from_slice(nonce);
    expected[32..].copy_from_slice(&unbound_receipt_key_binding(&key, &governance));
    verify_report(doc, nonce, policy, &expected).await?;
    Ok((key, governance))
}

/// Verify a job-node attestation (`purpose=jobs`): [`verify`]'s checks over a
/// quote binding see [`job_key_binding`]. Answers `(transport_key, job_key)`.
pub async fn verify_job_key(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    policy: &Policy,
) -> eyre::Result<([u8; 32], [u8; 32])> {
    let transport_key = hex32(&doc.transport_key)?;
    let job_key = hex32(
        doc.job_key
            .as_deref()
            .ok_or_else(|| eyre::eyre!("the attestation names no job key"))?,
    )?;
    let identity = doc.cluster_identity.as_deref().map(hex32).transpose()?;
    let mut expected = [0; 64];
    expected[..32].copy_from_slice(nonce);
    let binding = job_key_binding(
        &transport_key,
        &job_key,
        &doc.release.version,
        &doc.cluster,
        doc.node,
        identity.as_ref(),
    );
    expected[32..].copy_from_slice(&match doc.scratch.as_deref() {
        Some(scratch) => job_scratch_binding(&binding, scratch, doc.kms.as_ref()),
        None => binding,
    });
    verify_report(doc, nonce, policy, &expected).await?;
    Ok((transport_key, job_key))
}

/// Verify an orchestrator attestation (`purpose=orchestrator`): [`verify`]'s
/// checks over a quote binding the transport key and `cluster_identity`, the
/// one the caller expects the node to be a replica of. Answers the transport
/// key, so a request sealed to it reaches that replica only.
pub async fn verify_orchestrator(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    cluster_identity: &[u8; 32],
    policy: &Policy,
) -> eyre::Result<[u8; 32]> {
    verify_orchestrator_keys(doc, nonce, cluster_identity, policy)
        .await
        .map(|(transport_key, _)| transport_key)
}

/// [`verify_orchestrator`], and the cluster identity's hybrid key when the
/// document names one (asked with [`HYBRID_QUERY`]): then the quote must bind
/// [`hybrid_orchestrator_binding`], and the hybrid key's Ed25519 half must be
/// `cluster_identity`.
pub async fn verify_orchestrator_keys(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    cluster_identity: &[u8; 32],
    policy: &Policy,
) -> eyre::Result<([u8; 32], Option<HybridPublicKey>)> {
    if doc.cluster_identity.as_deref() != Some(hex::encode(cluster_identity).as_str()) {
        eyre::bail!("the attestation names another cluster identity than the expected one");
    }
    let transport_key = hex32(&doc.transport_key)?;
    let hybrid = doc
        .cluster_identity_hybrid
        .as_deref()
        .map(|h| hybrid_hex(h, cluster_identity, "cluster identity"))
        .transpose()?;
    let expected = match &hybrid {
        Some(h) => {
            let mut out = [0; 64];
            out[..32].copy_from_slice(nonce);
            out[32..].copy_from_slice(&hybrid_orchestrator_binding(&transport_key, h));
            out
        }
        None => orchestrator_report_data(nonce, &transport_key, cluster_identity),
    };
    verify_report(doc, nonce, policy, &expected).await?;
    Ok((transport_key, hybrid))
}

/// The quote is genuine (or an allowed mock), from a trusted image, and its
/// report data is `expected`.
async fn verify_report(
    doc: &AttestationDoc,
    nonce: &[u8; 32],
    policy: &Policy,
    expected: &[u8; 64],
) -> eyre::Result<()> {
    let _verified = verify_quote(&doc.quote, &doc.release.version, nonce, policy, expected).await?;
    Ok(())
}

/// The measurement registers of a quote, hex, as the quote carries them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuoteMeasurements {
    pub mrtd: String,
    pub rtmr0: String,
    pub rtmr1: String,
    pub rtmr2: String,
    pub rtmr3: String,
}

impl QuoteMeasurements {
    /// The registers of a parsed quote.
    #[must_use]
    pub fn of(body: &calimero_tee_attestation::QuoteBody) -> Self {
        Self {
            mrtd: body.mrtd.clone(),
            rtmr0: body.rtmr0.clone(),
            rtmr1: body.rtmr1.clone(),
            rtmr2: body.rtmr2.clone(),
            rtmr3: body.rtmr3.clone(),
        }
    }
}

/// What a verified real quote showed: its registers, and the release profile
/// they matched (with [`Measurements::Release`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedQuote {
    pub measurements: QuoteMeasurements,
    pub profile: Option<String>,
}

/// Verification needed a service it could not reach (Intel PCS, the release
/// host): says nothing about the quote, so a caller may try again.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct VerifierUnavailable(pub String);

/// Why `verify_attestation` failed: a collateral fetch is unavailability, the
/// rest are verdicts on the quote.
fn quote_verification_error(e: calimero_tee_attestation::AttestationError) -> eyre::Report {
    match e {
        calimero_tee_attestation::AttestationError::CollateralFetchFailed(_) => {
            VerifierUnavailable(format!("quote verification: {e}")).into()
        }
        e => eyre::eyre!("quote verification: {e:?}"),
    }
}

/// Why fetching release `version` failed: an unreachable release host is
/// unavailability, anything else (a 404, a bad signature) is a verdict.
fn release_fetch_error(version: &str, e: eyre::Report) -> eyre::Report {
    if e.chain()
        .any(|c| c.is::<calimero_tee_release::ReleaseUnreachable>())
    {
        return VerifierUnavailable(format!("mero-tee release {version}: {e:#}")).into();
    }
    eyre::eyre!("mero-tee release {version}: {e:#}")
}

/// The one quote check behind every verifier here: `quote_b64` is genuine (or
/// a mock `policy` allows), comes from an image `policy` trusts (judged
/// against the release the node names, `release`), and its report data is
/// exactly `expected`. Answers the verified registers of a real quote, `None`
/// for a mock.
pub(crate) async fn verify_quote(
    quote_b64: &str,
    release: &str,
    nonce: &[u8; 32],
    policy: &Policy,
    expected: &[u8; 64],
) -> eyre::Result<Option<VerifiedQuote>> {
    let quote = STANDARD.decode(quote_b64)?;
    if quote.starts_with(MOCK_QUOTE_HEADER) {
        if !policy.allow_mock {
            eyre::bail!("mock quote refused: this client only trusts real TEEs");
        }
        let start = MOCK_QUOTE_HEADER.len();
        let report = quote
            .get(start..start + 64)
            .ok_or_else(|| eyre::eyre!("short mock quote"))?;
        if report != expected {
            eyre::bail!("the quote does not bind this key, app and nonce");
        }
        return Ok(None);
    }
    // Refuse what no policy could admit before reaching for the network.
    let release = match &policy.measurements {
        Measurements::None => {
            eyre::bail!(
                "real quote refused: this client trusts no TD image (no measurement policy)"
            )
        }
        Measurements::Pinned(_) => None,
        Measurements::Release { min_version, .. } => Some(claimed_release(
            release,
            Some(min_version.as_deref().unwrap_or(DEFAULT_MIN_RELEASE)),
        )?),
    };
    let mut second = [0; 32];
    second.copy_from_slice(&expected[32..]);
    let result = calimero_tee_attestation::verify_attestation(&quote, nonce, &second)
        .await
        .map_err(quote_verification_error)?;
    judge(&result, policy, release).await.map(Some)
}

/// A cryptographically checked quote against `policy`'s measurements:
/// `release` is the (floor-checked) release a [`Measurements::Release`]
/// policy reads the allowed registers from.
async fn judge(
    result: &calimero_tee_attestation::VerificationResult,
    policy: &Policy,
    release: Option<String>,
) -> eyre::Result<VerifiedQuote> {
    let b = &result.quote.body;
    let (profile, matched) = match (&policy.measurements, release) {
        (Measurements::Pinned(m), _) => (m.clone(), None),
        (
            Measurements::Release {
                allowed_profiles, ..
            },
            Some(version),
        ) => {
            let release = fetch_release(version.clone())
                .await
                .map_err(|e| release_fetch_error(&version, e))?;
            let trusted: Vec<String> = allowed_profiles
                .iter()
                .filter(|p| policy.allow_debug_profiles || !is_debug_profile(p))
                .cloned()
                .collect();
            if trusted.is_empty() {
                eyre::bail!(
                    "every allowed profile ({}) is a debug image, which this policy does not trust",
                    allowed_profiles.join(", ")
                );
            }
            let allowed_profiles = &trusted;
            let name = release
                .matching_profile(
                    allowed_profiles,
                    &b.mrtd,
                    &b.rtmr0,
                    &b.rtmr1,
                    &b.rtmr2,
                    &b.rtmr3,
                )
                .ok_or_else(|| {
                    eyre::eyre!(
                        "the quote matches none of the allowed profiles ({}) of release {version}",
                        allowed_profiles.join(", ")
                    )
                })?;
            (release.profiles[name].clone(), Some(name.to_owned()))
        }
        _ => eyre::bail!("real quote refused: no measurement policy"),
    };
    result
        .policy_valid(&verifier_policy(&profile, &policy.allowed_tcb_statuses))
        .map_err(|r| eyre::eyre!("quote refused: {r:?}"))?;
    Ok(VerifiedQuote {
        measurements: QuoteMeasurements::of(b),
        profile: matched,
    })
}

/// Attests a node's transport key over HTTP, for the sealed client. Asks for
/// the interval form (`form=interval`), which a node answers without making a
/// quote; a node that does not know it answers a quote over this nonce. With
/// [`Policy::require_fresh_quote`] (a node attesting a peer) it asks for that
/// quote over this nonce, and takes nothing else.
#[derive(Debug, Clone)]
pub struct HttpAttestor {
    pub policy: Policy,
    /// Filled with the release the node's verified attestation names, for a
    /// caller that decides by it (a node sending an app's data to a peer).
    pub seen_release: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl calimero_sealed::client::Attest for HttpAttestor {
    fn attest_transport_key<'a>(
        &'a self,
        http: &'a reqwest::Client,
        api_url: &'a Url,
    ) -> BoxFuture<'a, eyre::Result<[u8; 32]>> {
        Box::pin(self.attest_with(http, api_url, |req, _nonce| req))
    }
}

impl HttpAttestor {
    /// Attest the node at `api_url` as [`calimero_sealed::client::Attest`]
    /// does, with `decorate` adding to the `GET /attestation` request what it
    /// needs of the fresh nonce (a node's peer header).
    pub async fn attest_with(
        &self,
        http: &reqwest::Client,
        api_url: &Url,
        decorate: impl FnOnce(reqwest::RequestBuilder, &[u8; 32]) -> reqwest::RequestBuilder,
    ) -> eyre::Result<[u8; 32]> {
        let nonce: [u8; 32] = rand_nonce();
        let mut url = calimero_sealed::client::resolve_path(api_url, "attestation")?;
        let _q = url
            .query_pairs_mut()
            .append_pair("nonce", &hex::encode(nonce));
        if !self.policy.require_fresh_quote {
            let _q = url.query_pairs_mut().append_pair("form", INTERVAL_FORM);
        }
        if let Some(h) = self.policy.app_hash {
            let _q = url
                .query_pairs_mut()
                .append_pair("appHash", &hex::encode(h));
        }
        let doc: AttestationDoc = decorate(http.get(url), &nonce)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let key = verify(&doc, &nonce, &self.policy).await?;
        if let Ok(mut seen) = self.seen_release.lock() {
            *seen = Some(doc.release.version.clone());
        }
        Ok(key)
    }
}

fn rand_nonce() -> [u8; 32] {
    ring::rand::generate(&ring::rand::SystemRandom::new())
        .expect("randomness")
        .expose()
}

#[cfg(test)]
mod tests {
    use calimero_tee_attestation::AttestationError as E;

    use super::*;

    #[test]
    fn a_collateral_fetch_failure_is_unavailability_not_a_verdict() {
        let down = quote_verification_error(E::CollateralFetchFailed("pcs down".into()));
        assert!(
            down.chain().any(|c| c.is::<VerifierUnavailable>()),
            "{down:#}"
        );
        let bad = quote_verification_error(E::QuoteVerificationFailed("bad sig".into()));
        assert!(
            !bad.chain().any(|c| c.is::<VerifierUnavailable>()),
            "{bad:#}"
        );
    }

    #[test]
    fn an_unreachable_release_host_is_unavailability_a_bad_release_is_not() {
        let down = eyre::Report::new(calimero_tee_release::ReleaseUnreachable("503".into()))
            .wrap_err("fetch");
        let down = release_fetch_error("1.0.0", down);
        assert!(
            down.chain().any(|c| c.is::<VerifierUnavailable>()),
            "{down:#}"
        );
        let bad = release_fetch_error("1.0.0", eyre::eyre!("failed signature verification"));
        assert!(
            !bad.chain().any(|c| c.is::<VerifierUnavailable>()),
            "{bad:#}"
        );
    }

    fn doc(version: &str) -> AttestationDoc {
        AttestationDoc {
            // Not a mock quote, so the measurement policy decides first.
            quote: STANDARD.encode(b"not a quote"),
            transport_key: hex::encode([1; 32]),
            app_hash: hex::encode([0; 32]),
            nonce: hex::encode([2; 32]),
            release: Release {
                version: version.into(),
                profile: "locked-read-only".into(),
            },
            cluster: "c".into(),
            node: 1,
            mock: false,
            receipt_key: None,
            receipt_key_hybrid: None,
            governance: None,
            kms: None,
            job_key: None,
            cluster_identity: None,
            cluster_identity_hybrid: None,
            interval: None,
            scratch: None,
        }
    }

    fn mock_job_doc(transport: [u8; 32], job: [u8; 32], nonce: [u8; 32]) -> AttestationDoc {
        let mut report = [0; 64];
        report[..32].copy_from_slice(&nonce);
        report[32..].copy_from_slice(&job_key_binding(
            &transport,
            &job,
            "2.4.0",
            "c",
            1,
            Some(&[4; 32]),
        ));
        let quote = calimero_tee_attestation::generate_mock_attestation(report).quote_bytes;
        AttestationDoc {
            quote: STANDARD.encode(quote),
            transport_key: hex::encode(transport),
            job_key: Some(hex::encode(job)),
            cluster_identity: Some(hex::encode([4; 32])),
            cluster_identity_hybrid: None,
            mock: true,
            nonce: hex::encode(nonce),
            ..doc("2.4.0")
        }
    }

    /// A receipt-key document as node `node` of cluster `cluster` answers it.
    fn mock_receipt_doc(cluster: &str, node: u64, nonce: [u8; 32]) -> AttestationDoc {
        let mut report = [0; 64];
        report[..32].copy_from_slice(&nonce);
        report[32..].copy_from_slice(&receipt_key_binding(
            &[5; 32],
            &Governance::default(),
            cluster,
            node,
        ));
        let quote = calimero_tee_attestation::generate_mock_attestation(report).quote_bytes;
        AttestationDoc {
            quote: STANDARD.encode(quote),
            receipt_key: Some(hex::encode([5; 32])),
            receipt_key_hybrid: None,
            governance: Some(Governance::default()),
            cluster: cluster.into(),
            node,
            mock: true,
            nonce: hex::encode(nonce),
            ..doc("2.4.0")
        }
    }

    /// A receipt-key quote names the node and cluster it was made for: one
    /// node's quote relabelled as another's, or another cluster's, is refused.
    #[tokio::test]
    async fn a_receipt_key_quote_is_bound_to_its_node_and_cluster() {
        let mock = Policy {
            allow_mock: true,
            ..Policy::default()
        };
        let nonce = [7; 32];
        let good = mock_receipt_doc("c", 1, nonce);
        assert!(verify_receipt_key(&good, &nonce, "c", 1, &mock)
            .await
            .is_ok());
        // Relabelled: the document's own fields say node 2, the quote node 1.
        let as_node_2 = AttestationDoc {
            node: 2,
            ..good.clone()
        };
        assert!(
            verify_receipt_key(&as_node_2, &nonce, "c", 2, &mock)
                .await
                .is_err(),
            "node 1's quote verified as node 2's"
        );
        let as_other_cluster = AttestationDoc {
            cluster: "d".into(),
            ..good.clone()
        };
        assert!(
            verify_receipt_key(&as_other_cluster, &nonce, "d", 1, &mock)
                .await
                .is_err(),
            "cluster c's quote verified as cluster d's"
        );
        // The caller's expectation decides, not the document's fields.
        assert!(verify_receipt_key(&good, &nonce, "c", 2, &mock)
            .await
            .is_err());
        assert!(verify_receipt_key(&good, &nonce, "d", 1, &mock)
            .await
            .is_err());
        // The length prefix keeps one name apart from a longer one.
        assert_ne!(
            receipt_key_binding(&[5; 32], &Governance::default(), "c", 1),
            receipt_key_binding(&[5; 32], &Governance::default(), "c\0", 1)
        );
    }

    /// A document that names a hybrid receipt key verifies only when the quote
    /// binds that whole key (`receipt-key.v4`): the key named beside a quote of
    /// the Ed25519 form, a quote of the hybrid form with the key left out, a
    /// hybrid key whose Ed25519 half is another key, all are refused.
    #[tokio::test]
    async fn a_hybrid_receipt_key_quote_binds_the_whole_hybrid_key() {
        let mock = mock_allowed();
        let nonce = [7; 32];
        let pair = calimero_identity::hybrid::HybridKeyPair::from_seed(&[5; 32]);
        let hybrid = pair.public_key();
        let ed = hybrid.ed25519();
        let quote = |binding: [u8; 32]| {
            let mut report = [0; 64];
            report[..32].copy_from_slice(&nonce);
            report[32..].copy_from_slice(&binding);
            STANDARD.encode(calimero_tee_attestation::generate_mock_attestation(report).quote_bytes)
        };
        let v4 = quote(hybrid_receipt_key_binding(
            hybrid,
            &Governance::default(),
            "c",
            1,
        ));
        let good = AttestationDoc {
            quote: v4.clone(),
            receipt_key: Some(hex::encode(ed)),
            receipt_key_hybrid: Some(hex::encode(hybrid.as_bytes())),
            ..mock_receipt_doc("c", 1, nonce)
        };
        let keys = verify_receipt_keys(&good, &nonce, "c", 1, &mock)
            .await
            .unwrap();
        assert_eq!(keys.ed25519, ed);
        assert_eq!(keys.hybrid.as_ref(), Some(hybrid));
        // Another node's or cluster's: refused as the Ed25519 form is.
        assert!(verify_receipt_keys(&good, &nonce, "c", 2, &mock)
            .await
            .is_err());
        // The hybrid key left out of a quote that binds it: not the Ed25519 form.
        let stripped = AttestationDoc {
            receipt_key_hybrid: None,
            ..good.clone()
        };
        assert!(verify_receipt_keys(&stripped, &nonce, "c", 1, &mock)
            .await
            .is_err());
        // Named beside a quote of the Ed25519 form: the quote does not bind it.
        let v3 = AttestationDoc {
            quote: quote(receipt_key_binding(&ed, &Governance::default(), "c", 1)),
            ..good.clone()
        };
        assert!(verify_receipt_keys(&v3, &nonce, "c", 1, &mock)
            .await
            .is_err());
        // Without the hybrid key, the Ed25519 form still verifies, as Ed25519 only.
        let classic = AttestationDoc {
            receipt_key_hybrid: None,
            ..v3
        };
        let keys = verify_receipt_keys(&classic, &nonce, "c", 1, &mock)
            .await
            .unwrap();
        assert!(keys.hybrid.is_none());
        // A hybrid key whose Ed25519 half is not the receipt key.
        let other = calimero_identity::hybrid::HybridKeyPair::from_seed(&[6; 32]);
        let mixed = AttestationDoc {
            quote: quote(hybrid_receipt_key_binding(
                other.public_key(),
                &Governance::default(),
                "c",
                1,
            )),
            receipt_key_hybrid: Some(hex::encode(other.public_key().as_bytes())),
            ..good
        };
        assert!(verify_receipt_keys(&mixed, &nonce, "c", 1, &mock)
            .await
            .is_err());
    }

    /// An earlier release's quote (`receipt-key.v2`) verifies only as unbound,
    /// and a bound quote never as unbound: the two forms do not stand for each
    /// other.
    #[tokio::test]
    async fn an_unbound_receipt_key_quote_is_not_a_bound_one() {
        let mock = Policy {
            allow_mock: true,
            ..Policy::default()
        };
        let nonce = [7; 32];
        let mut report = [0; 64];
        report[..32].copy_from_slice(&nonce);
        report[32..].copy_from_slice(&unbound_receipt_key_binding(
            &[5; 32],
            &Governance::default(),
        ));
        let quote = calimero_tee_attestation::generate_mock_attestation(report).quote_bytes;
        let earlier = AttestationDoc {
            quote: STANDARD.encode(quote),
            ..mock_receipt_doc("c", 1, nonce)
        };
        let (key, _) = verify_unbound_receipt_key(&earlier, &nonce, &mock)
            .await
            .expect("an earlier release's quote verifies as unbound");
        assert_eq!(key, [5; 32]);
        assert!(verify_receipt_key(&earlier, &nonce, "c", 1, &mock)
            .await
            .is_err());
        let bound = mock_receipt_doc("c", 1, nonce);
        assert!(verify_unbound_receipt_key(&bound, &nonce, &mock)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn a_job_key_attestation_binds_both_keys() {
        let mock = Policy {
            allow_mock: true,
            ..Policy::default()
        };
        let nonce = [7; 32];
        let good = mock_job_doc([1; 32], [2; 32], nonce);
        let (t, j) = verify_job_key(&good, &nonce, &mock).await.unwrap();
        assert_eq!((t, j), ([1; 32], [2; 32]));
        let swapped_job = AttestationDoc {
            job_key: Some(hex::encode([3; 32])),
            ..good.clone()
        };
        assert!(verify_job_key(&swapped_job, &nonce, &mock).await.is_err());
        // The identity a job node takes work from is attested: another one does not verify,
        // nor does one left out or put in.
        for identity in [Some(hex::encode([5; 32])), None] {
            let swapped = AttestationDoc {
                cluster_identity: identity,
                cluster_identity_hybrid: None,
                ..good.clone()
            };
            assert!(verify_job_key(&swapped, &nonce, &mock).await.is_err());
        }
        let swapped_release = AttestationDoc {
            release: Release {
                version: "2.9.0".into(),
                ..good.release.clone()
            },
            ..good.clone()
        };
        assert!(verify_job_key(&swapped_release, &nonce, &mock)
            .await
            .is_err());
        let swapped_cluster = AttestationDoc {
            cluster: "other".into(),
            ..good.clone()
        };
        assert!(verify_job_key(&swapped_cluster, &nonce, &mock)
            .await
            .is_err());
        let swapped_node = AttestationDoc {
            node: 2,
            ..good.clone()
        };
        assert!(verify_job_key(&swapped_node, &nonce, &mock).await.is_err());
        let swapped_transport = AttestationDoc {
            transport_key: hex::encode([4; 32]),
            ..good.clone()
        };
        assert!(verify_job_key(&swapped_transport, &nonce, &mock)
            .await
            .is_err());
        assert!(verify_job_key(&good, &[8; 32], &mock).await.is_err());
        let none = AttestationDoc {
            job_key: None,
            cluster_identity: None,
            cluster_identity_hybrid: None,
            ..good.clone()
        };
        let err = verify_job_key(&none, &nonce, &mock).await.unwrap_err();
        assert!(err.to_string().contains("no job key"), "{err}");
        assert!(verify_job_key(&good, &nonce, &Policy::default())
            .await
            .is_err());
    }

    fn mock_orchestrator_doc(
        transport: [u8; 32],
        identity: [u8; 32],
        nonce: [u8; 32],
    ) -> AttestationDoc {
        let report = orchestrator_report_data(&nonce, &transport, &identity);
        let quote = calimero_tee_attestation::generate_mock_attestation(report).quote_bytes;
        AttestationDoc {
            quote: STANDARD.encode(quote),
            transport_key: hex::encode(transport),
            cluster_identity: Some(hex::encode(identity)),
            cluster_identity_hybrid: None,
            mock: true,
            nonce: hex::encode(nonce),
            ..doc("2.4.0")
        }
    }

    fn mock_allowed() -> Policy {
        Policy {
            allow_mock: true,
            ..Policy::default()
        }
    }

    #[tokio::test]
    async fn an_orchestrator_attestation_answers_the_bound_transport_key() {
        let nonce = [7; 32];
        let good = mock_orchestrator_doc([1; 32], [4; 32], nonce);
        let key = verify_orchestrator(&good, &nonce, &[4; 32], &mock_allowed())
            .await
            .unwrap();
        assert_eq!(key, [1; 32]);
    }

    /// Asked with `hybrid=true`, an orchestrator attestation binds the hybrid
    /// cluster identity (`orchestrator.v2`): it verifies with the identity's
    /// Ed25519 half and answers the hybrid key; the key left out, or named
    /// beside a quote of the Ed25519 form, is refused.
    #[tokio::test]
    async fn a_hybrid_orchestrator_attestation_binds_the_hybrid_identity() {
        let nonce = [7; 32];
        let pair = calimero_identity::hybrid::HybridKeyPair::from_seed(&[4; 32]);
        let hybrid = pair.public_key();
        let identity = hybrid.ed25519();
        let mut report = [0; 64];
        report[..32].copy_from_slice(&nonce);
        report[32..].copy_from_slice(&hybrid_orchestrator_binding(&[1; 32], hybrid));
        let good = AttestationDoc {
            quote: STANDARD
                .encode(calimero_tee_attestation::generate_mock_attestation(report).quote_bytes),
            cluster_identity_hybrid: Some(hex::encode(hybrid.as_bytes())),
            ..mock_orchestrator_doc([1; 32], identity, nonce)
        };
        let (transport, answered) =
            verify_orchestrator_keys(&good, &nonce, &identity, &mock_allowed())
                .await
                .unwrap();
        assert_eq!(transport, [1; 32]);
        assert_eq!(answered.as_ref(), Some(hybrid));
        let stripped = AttestationDoc {
            cluster_identity_hybrid: None,
            ..good.clone()
        };
        assert!(
            verify_orchestrator_keys(&stripped, &nonce, &identity, &mock_allowed())
                .await
                .is_err()
        );
        let v1 = AttestationDoc {
            cluster_identity_hybrid: Some(hex::encode(hybrid.as_bytes())),
            ..mock_orchestrator_doc([1; 32], identity, nonce)
        };
        assert!(
            verify_orchestrator_keys(&v1, &nonce, &identity, &mock_allowed())
                .await
                .is_err()
        );
        // The Ed25519 form still answers no hybrid key.
        let (_, none) = verify_orchestrator_keys(
            &mock_orchestrator_doc([1; 32], identity, nonce),
            &nonce,
            &identity,
            &mock_allowed(),
        )
        .await
        .unwrap();
        assert!(none.is_none());
    }

    #[tokio::test]
    async fn an_orchestrator_attestation_refuses_a_wrong_or_replayed_nonce() {
        let good = mock_orchestrator_doc([1; 32], [4; 32], [7; 32]);
        assert!(
            verify_orchestrator(&good, &[8; 32], &[4; 32], &mock_allowed())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn an_orchestrator_attestation_refuses_an_unapproved_release() {
        let nonce = [7; 32];
        let good = mock_orchestrator_doc([1; 32], [4; 32], nonce);
        // A mock quote is refused unless the policy allows one.
        let err = verify_orchestrator(&good, &nonce, &[4; 32], &Policy::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("mock"), "{err}");
        // A release below the floor is refused whatever its quote binds.
        let old = AttestationDoc {
            release: Release {
                version: "2.3.9".into(),
                ..good.release.clone()
            },
            ..good
        };
        let policy = Policy {
            allow_mock: false,
            measurements: Measurements::Release {
                allowed_profiles: vec!["locked-read-only".into()],
                min_version: Some("2.4.0".into()),
            },
            ..Policy::default()
        };
        assert!(verify_orchestrator(&old, &nonce, &[4; 32], &policy)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn an_orchestrator_attestation_refuses_a_transport_key_the_quote_does_not_bind() {
        let nonce = [7; 32];
        let good = mock_orchestrator_doc([1; 32], [4; 32], nonce);
        let swapped = AttestationDoc {
            transport_key: hex::encode([2; 32]),
            ..good
        };
        let err = verify_orchestrator(&swapped, &nonce, &[4; 32], &mock_allowed())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("does not bind"), "{err}");
    }

    #[tokio::test]
    async fn an_orchestrator_attestation_refuses_another_cluster_identity() {
        let nonce = [7; 32];
        // A replica of another cluster, honestly attested.
        let theirs = mock_orchestrator_doc([1; 32], [5; 32], nonce);
        assert!(
            verify_orchestrator(&theirs, &nonce, &[4; 32], &mock_allowed())
                .await
                .is_err()
        );
        // A document that names the expected identity over a quote binding another.
        let relabelled = AttestationDoc {
            cluster_identity: Some(hex::encode([4; 32])),
            cluster_identity_hybrid: None,
            ..theirs
        };
        assert!(
            verify_orchestrator(&relabelled, &nonce, &[4; 32], &mock_allowed())
                .await
                .is_err()
        );
        // A document that names another identity than its quote binds.
        let good = mock_orchestrator_doc([1; 32], [4; 32], nonce);
        let named_other = AttestationDoc {
            cluster_identity: Some(hex::encode([5; 32])),
            cluster_identity_hybrid: None,
            ..good.clone()
        };
        let err = verify_orchestrator(&named_other, &nonce, &[4; 32], &mock_allowed())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cluster identity"), "{err}");
        let unnamed = AttestationDoc {
            cluster_identity: None,
            cluster_identity_hybrid: None,
            ..good
        };
        assert!(
            verify_orchestrator(&unnamed, &nonce, &[4; 32], &mock_allowed())
                .await
                .is_err()
        );
    }

    /// A quote of another purpose, over the same keys, never verifies as
    /// `orchestrator`: the domain separators differ.
    #[tokio::test]
    async fn an_orchestrator_attestation_refuses_a_quote_of_another_purpose() {
        let nonce = [7; 32];
        let jobs = mock_job_doc([1; 32], [4; 32], nonce);
        assert!(
            verify_orchestrator(&jobs, &nonce, &[4; 32], &mock_allowed())
                .await
                .is_err()
        );
        let transport = report_data(&nonce, &[0; 32], &[1; 32]);
        let plain = mock_doc(transport, None);
        assert!(
            verify_orchestrator(&plain, &nonce, &[4; 32], &mock_allowed())
                .await
                .is_err()
        );
        // And an orchestrator quote is no job-node, plain or receipt attestation.
        let orch = mock_orchestrator_doc([1; 32], [4; 32], nonce);
        assert!(verify_job_key(&orch, &nonce, &mock_allowed())
            .await
            .is_err());
        assert!(verify(&orch, &nonce, &mock_allowed()).await.is_err());
    }

    #[test]
    fn the_orchestrator_binding_matches_the_published_vector() {
        assert_eq!(
            hex::encode(orchestrator_binding(&[0x11; 32], &[0x22; 32])),
            "76ab4fa834964fb72f38273d59bd11135f054970e06c991ff73a137cfbe45bdb"
        );
        assert_ne!(
            orchestrator_binding(&[0x11; 32], &[0x22; 32]),
            orchestrator_binding(&[0x22; 32], &[0x11; 32])
        );
    }

    #[test]
    fn a_document_without_a_job_key_serializes_as_before() {
        let v = serde_json::to_value(doc("2.4.0")).unwrap();
        assert!(v.get("jobKey").is_none());
    }

    /// A receipt holds for its result and key only.
    #[test]
    fn receipts_bind_their_result_and_key() {
        use ed25519_dalek::Signer;
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let key = sk.verifying_key().to_bytes();
        let result = serde_json::json!({ "b": 1, "a": [1, 2] });
        let hash = Receipt::hash_result(&result);
        let r = Receipt {
            app: "app".into(),
            index: 7,
            result_hash: hash.clone(),
            node: 2,
            key: hex::encode(key),
            signature: hex::encode(sk.sign(&Receipt::message("app", 7, &hash, 2)).to_bytes()),
            hybrid_signature: None,
        };
        assert!(r.verify(&key, &result));
        // Key order does not matter (canonical JSON), the values do.
        assert!(r.verify(&key, &serde_json::json!({ "a": [1, 2], "b": 1 })));
        assert!(!r.verify(&key, &serde_json::json!({ "a": [1, 2], "b": 2 })));
        assert!(!r.verify(&[9; 32], &result));
        let moved = Receipt { index: 8, ..r };
        assert!(!moved.verify(&key, &result));
    }

    /// An account proof holds for its statement and key only, and its bytes
    /// are the published vector mdma checks too (`calimero-network/mdma`,
    /// `tests/test_v2_node_account_proof.py`).
    #[test]
    fn an_account_proof_binds_its_statement_and_key() {
        use ed25519_dalek::Signer;
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let key = sk.verifying_key().to_bytes();
        let statement = AccountStatement {
            cluster: "eu-shared-1".into(),
            node: 2,
            account: "acct-A".into(),
            nonce: "n0nce-0123456789abcdef".into(),
            audience: "mdma".into(),
            issued_at: 1_700_000_000,
            expires_at: 1_700_000_300,
        };
        let message = statement.message();
        assert_eq!(
            message,
            b"calimero.account-proof.v1\0{\"account\":\"acct-A\",\"audience\":\"mdma\",\"cluster\":\"eu-shared-1\",\"expiresAt\":1700000300,\"issuedAt\":1700000000,\"node\":2,\"nonce\":\"n0nce-0123456789abcdef\"}"
        );
        assert_eq!(
            hex::encode(key),
            "6e7a1cdd29b0b78fd13af4c5598feff4ef2a97166e3ca6f2e4fbfccd80505bf1"
        );
        let proof = AccountProof {
            statement: statement.clone(),
            key: hex::encode(key),
            signature: hex::encode(sk.sign(&message).to_bytes()),
            hybrid_signature: None,
        };
        assert_eq!(
            proof.signature,
            "e68bd3aa01d968d879599c293068ae604d018430a42e37f81efaddb59542bd934e7797ce3af78f81a8e47a76d8575bf29a0c9724fe34c8398dc5072298d29807"
        );
        assert!(proof.verify(&key));
        assert!(!proof.verify(&[9; 32]));
        let other = AccountProof {
            statement: AccountStatement {
                account: "acct-B".into(),
                ..statement
            },
            ..proof
        };
        assert!(!other.verify(&key));
    }

    /// A node's configured peer floor may raise the built-in one, never lower it.
    #[test]
    fn a_configured_floor_is_never_below_the_built_in_one() {
        assert_eq!(configured_min_release("2.4.0").unwrap(), "2.4.0");
        assert_eq!(
            configured_min_release(&format!("mero-tee-v{DEFAULT_MIN_RELEASE}")).unwrap(),
            DEFAULT_MIN_RELEASE
        );
        let err = configured_min_release("2.3.7").unwrap_err().to_string();
        assert!(err.contains("below the built-in floor"), "{err}");
        assert!(configured_min_release("latest").is_err());
    }

    /// The profile a node runs as is the one its own registers match in the
    /// signed release, not the one it is told.
    #[test]
    fn a_nodes_own_profile_is_the_one_its_registers_match() {
        let reg = |c: char| c.to_string().repeat(96);
        let profile = |rtmr3: char| calimero_tee_release::ProfileMeasurements {
            allowed_mrtd: vec![reg('a')],
            allowed_rtmr0: Vec::new(),
            allowed_rtmr1: vec![reg('1')],
            allowed_rtmr2: vec![reg('2')],
            allowed_rtmr3: vec![reg(rtmr3)],
        };
        let release = calimero_tee_release::NodeRelease {
            version: "2.4.0".into(),
            profiles: [
                ("locked-read-only".to_owned(), profile('3')),
                ("debug-read-only".to_owned(), profile('d')),
            ]
            .into(),
        };
        let measured = |rtmr3: char| QuoteMeasurements {
            mrtd: reg('a'),
            rtmr0: reg('0'),
            rtmr1: reg('1'),
            rtmr2: reg('2'),
            rtmr3: reg(rtmr3),
        };
        check_own_profile(&release, "locked-read-only", &measured('3')).unwrap();
        check_own_profile(&release, "debug-read-only", &measured('d')).unwrap();
        // A locked image told it is a debug one (so it would trust debug peers).
        let err = check_own_profile(&release, "debug-read-only", &measured('3'))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("measures as profile locked-read-only"),
            "{err}"
        );
        let err = check_own_profile(&release, "locked-read-only", &measured('9'))
            .unwrap_err()
            .to_string();
        assert!(err.contains("match no profile"), "{err}");
    }

    #[tokio::test]
    async fn a_real_quote_needs_a_measurement_policy() {
        let err = verify(&doc("2.4.0"), &[2; 32], &Policy::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no measurement policy"), "{err}");
    }

    /// With no floor named, the default floor applies: an old release is not trusted.
    #[tokio::test]
    async fn the_default_floor_applies_when_none_is_named() {
        let policy = Policy {
            measurements: Measurements::Release {
                allowed_profiles: vec!["locked-read-only".into()],
                min_version: None,
            },
            ..Policy::default()
        };
        let err = verify(&doc("2.3.9"), &[2; 32], &policy).await.unwrap_err();
        assert!(err.to_string().contains(DEFAULT_MIN_RELEASE), "{err}");
    }

    #[test]
    fn debug_profiles_are_recognised() {
        assert!(is_debug_profile("debug-read-only"));
        assert!(is_debug_profile("locked-DEBUG"));
        assert!(!is_debug_profile("locked-read-only"));
    }

    #[tokio::test]
    async fn a_release_below_the_floor_is_refused_before_any_fetch() {
        let policy = Policy {
            measurements: Measurements::Release {
                allowed_profiles: vec!["locked-read-only".into()],
                min_version: Some("2.4.0".into()),
            },
            ..Policy::default()
        };
        let err = verify(&doc("2.3.9"), &[2; 32], &policy).await.unwrap_err();
        assert!(err.to_string().contains("older than the minimum"), "{err}");
        let err = verify(&doc("not-a-version"), &[2; 32], &policy)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no valid mero-tee release"),
            "{err}"
        );
    }

    /// A quote that passed the cryptographic check, from a TD whose registers
    /// are all zero (a mock quote's, re-labelled as a real platform's verdict).
    fn checked_quote() -> calimero_tee_attestation::VerificationResult {
        let mut report = [0; 64];
        report[..32].copy_from_slice(&[2; 32]);
        let quote = calimero_tee_attestation::generate_mock_attestation(report).quote_bytes;
        let mut result =
            calimero_tee_attestation::verify_mock_attestation(&quote, &[2; 32], &[0; 32]).unwrap();
        result.tcb_status = Some("UpToDate".into());
        result.tcb_evaluation_data_number =
            Some(calimero_tee_attestation::DEFAULT_MIN_TCB_EVALUATION_DATA_NUMBER);
        result
    }

    fn pinned(mrtd: &str) -> Policy {
        let zero = "00".repeat(48);
        Policy {
            measurements: Measurements::Pinned(calimero_tee_release::ProfileMeasurements {
                allowed_mrtd: vec![mrtd.to_owned()],
                allowed_rtmr0: vec![],
                allowed_rtmr1: vec![zero.clone()],
                allowed_rtmr2: vec![zero.clone()],
                allowed_rtmr3: vec![zero],
            }),
            ..Policy::default()
        }
    }

    /// The step every real quote passes after DCAP: registers outside the
    /// allowlist are refused, and the verified registers are answered.
    #[tokio::test]
    async fn a_checked_quote_from_another_image_is_refused() {
        let result = checked_quote();
        let ok = judge(&result, &pinned(&"00".repeat(48)), None)
            .await
            .unwrap();
        assert_eq!(ok.measurements.mrtd, "00".repeat(48));
        assert_eq!(ok.profile, None);
        let err = judge(&result, &pinned(&"ab".repeat(48)), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("MeasurementMismatch"), "{err}");
        let err = judge(&result, &Policy::default(), None).await.unwrap_err();
        assert!(err.to_string().contains("no measurement policy"), "{err}");
    }

    /// Peers, clients and job attestation all reach `judge`: an `UpToDate`
    /// computed against Intel TCB evaluation data below the floor (a
    /// collateral source serving an older, still-signed baseline), or of
    /// unknown age, admits nothing.
    #[tokio::test]
    async fn a_verdict_from_collateral_below_the_floor_is_refused() {
        for number in [Some(17), None] {
            let mut result = checked_quote();
            result.tcb_evaluation_data_number = number;
            let err = judge(&result, &pinned(&"00".repeat(48)), None)
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("TcbEvaluationDataTooOld"),
                "{number:?}: {err}"
            );
        }
    }

    fn evidence() -> calimero_tee_attestation::KmsEvidence {
        calimero_tee_attestation::KmsEvidence {
            kms_host: "kms.internal:8080".into(),
            release: "2.4.1".into(),
            profile: Some("locked-read-only".into()),
            mrtd: "aa".repeat(48),
            rtmr0: "00".repeat(48),
            rtmr1: "11".repeat(48),
            rtmr2: "22".repeat(48),
            rtmr3: "33".repeat(48),
            tcb_status: Some("UpToDate".into()),
            quote_sha256: "44".repeat(32),
            verified_at: 1_790_000_000,
            mock: false,
        }
    }

    /// A mock-quoted document over `report`, reporting `kms`.
    fn mock_doc(report: [u8; 64], kms: Option<KmsKeys>) -> AttestationDoc {
        let mut quote = MOCK_QUOTE_HEADER.to_vec();
        quote.extend_from_slice(&report);
        quote.resize(256, 0);
        AttestationDoc {
            quote: STANDARD.encode(quote),
            mock: true,
            kms,
            ..doc("2.4.0")
        }
    }

    fn mock_policy() -> Policy {
        Policy {
            allow_mock: true,
            ..Policy::default()
        }
    }

    /// The KMS a node reports passes only with a quote that binds it: a relay
    /// or host that swaps the record, adds one, or strips it is caught by the
    /// same check that attests the transport key.
    #[tokio::test]
    async fn the_reported_kms_is_bound_into_the_quote() {
        let nonce = [2; 32];
        let transport = [1; 32];
        let kms = KmsKeys {
            storage: Some(evidence()),
            disk: None,
        };
        let bound = kms_report_data(&nonce, &[0; 32], &transport, &kms);
        let key = verify(&mock_doc(bound, Some(kms.clone())), &nonce, &mock_policy())
            .await
            .expect("a quote that binds the record passes");
        assert_eq!(key, transport);

        let mut swapped = kms.clone();
        if let Some(storage) = swapped.storage.as_mut() {
            storage.mrtd = "bb".repeat(48);
        }
        assert!(
            verify(&mock_doc(bound, Some(swapped)), &nonce, &mock_policy())
                .await
                .is_err(),
            "another KMS's registers"
        );
        assert!(
            verify(&mock_doc(bound, None), &nonce, &mock_policy())
                .await
                .is_err(),
            "the record stripped"
        );
        let plain = report_data(&nonce, &[0; 32], &transport);
        assert!(
            verify(&mock_doc(plain, Some(kms)), &nonce, &mock_policy())
                .await
                .is_err(),
            "a record added to a quote that binds none"
        );
        // A node that reports nothing verifies as it always has.
        verify(&mock_doc(plain, None), &nonce, &mock_policy())
            .await
            .expect("an older node's document");
    }

    #[test]
    fn the_kms_binding_never_equals_the_transport_binding() {
        let inner = attest_transport_binding(&[0; 32], &[1; 32]);
        assert_ne!(kms_evidence_binding(&inner, &KmsKeys::default()), inner);
        let one = KmsKeys {
            storage: Some(evidence()),
            disk: None,
        };
        let other = KmsKeys {
            storage: None,
            disk: Some(evidence()),
        };
        assert_ne!(
            kms_evidence_binding(&inner, &one),
            kms_evidence_binding(&inner, &other),
            "which key a record is for is bound too"
        );
    }

    /// Fixed vector, recomputed by the attestation verifier (mero-tee
    /// `attestation-verifier/api/verify.js`) from the JSON a node sends: the
    /// two are separate implementations of one binding, and this keeps them
    /// the same one.
    #[test]
    fn the_kms_binding_matches_the_published_vector() {
        let kms = KmsKeys {
            storage: Some(evidence()),
            disk: Some(calimero_tee_attestation::KmsEvidence {
                profile: None,
                tcb_status: None,
                mock: true,
                ..evidence()
            }),
        };
        assert_eq!(hex::encode(kms.digest()), KMS_EVIDENCE_DIGEST_VECTOR);
        assert_eq!(
            hex::encode(kms_evidence_binding(&[0x11; 32], &kms)),
            KMS_BINDING_VECTOR
        );
    }

    const KMS_EVIDENCE_DIGEST_VECTOR: &str =
        "5e10682b9a71691f98f4a3d2bae3b5e752e7dd217fe16dedfba8396945786666";
    const KMS_BINDING_VECTOR: &str =
        "892223f0ed9f341a78158d181b1edca07a8b8bfeeaadce491361c094abd75aa3";

    #[test]
    fn pinned_measurements_become_a_fail_closed_verifier_policy() {
        let m = calimero_tee_release::ProfileMeasurements {
            allowed_mrtd: vec!["aa".into()],
            allowed_rtmr0: vec![],
            allowed_rtmr1: vec!["b1".into()],
            allowed_rtmr2: vec!["b2".into()],
            allowed_rtmr3: vec!["b3".into()],
        };
        let p = verifier_policy(&m, &[]);
        assert_eq!(p.allowed_mrtd, vec!["aa".to_owned()]);
        assert!(p.allowed_tcb_statuses.is_empty()); // UpToDate only
        assert!(!p.accept_mock);
        assert!(p.require_app_hash);
    }

    /// A cluster deployed with the defaults binds the bytes it bound before
    /// `deployments` and `deployers` existed, so its receipt keys verify for
    /// clients that know neither; a granted cluster binds both, after the
    /// other three, and an attested document without them reads as the
    /// defaults.
    #[test]
    fn the_default_governance_binds_the_bytes_it_did_before_deployers() {
        assert_eq!(
            Governance::default().canonical(),
            br#"{"releases":"owner","appUpgrades":"owner","outbound":"owner"}"#
        );
        let granted = Governance {
            deployments: Deployments::Granted,
            deployers: Deployers::Owner,
            ..Governance::default()
        };
        assert_eq!(
            String::from_utf8(granted.canonical()).unwrap(),
            r#"{"releases":"owner","appUpgrades":"owner","outbound":"owner","deployments":"granted","deployers":"owner"}"#
        );
        assert_ne!(
            receipt_key_binding(&[1; 32], &granted, "c", 1),
            receipt_key_binding(&[1; 32], &Governance::default(), "c", 1)
        );
        let old: Governance = serde_json::from_slice(
            br#"{"releases":"operator","appUpgrades":"owner","outbound":"owner"}"#,
        )
        .unwrap();
        assert_eq!(old.deployments, Deployments::Open);
        assert_eq!(old.deployers, Deployers::Operator);
        assert_eq!(old.sign_up, SignUp::Open);
    }

    /// A cluster whose sign-up is not open binds it, last; an open one binds
    /// the bytes it did before `signUp` existed.
    #[test]
    fn a_sign_up_policy_is_bound_only_when_not_open() {
        let invite = Governance {
            sign_up: SignUp::Invite,
            ..Governance::default()
        };
        assert_eq!(
            String::from_utf8(invite.canonical()).unwrap(),
            r#"{"releases":"owner","appUpgrades":"owner","outbound":"owner","signUp":"invite"}"#
        );
        let closed = Governance {
            sign_up: SignUp::Closed,
            ..invite.clone()
        };
        assert_ne!(
            receipt_key_binding(&[1; 32], &closed, "c", 1),
            receipt_key_binding(&[1; 32], &invite, "c", 1)
        );
    }

    /// What a node's interval answer is made of, and how a test spoils it.
    #[derive(Default)]
    struct Interval {
        /// Sign this nonce instead of the one asked for.
        signed_nonce: Option<[u8; 32]>,
        /// Bind this key in the quote instead of the one that signs.
        bound_key: Option<[u8; 32]>,
        /// Flip a bit of the signature.
        bad_signature: bool,
    }

    const NOW: u64 = 1_800_000_000;

    /// A mock interval answer to `nonce` for transport key `[1; 32]`, made at `issued_at`.
    fn interval_doc(nonce: [u8; 32], issued_at: u64, o: &Interval) -> AttestationDoc {
        use ed25519_dalek::Signer;
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let quote_nonce = [3; 32];
        let report = interval_report_data(
            &quote_nonce,
            &[1; 32],
            &o.bound_key.unwrap_or(public),
            issued_at,
        );
        let mut signature = key
            .sign(&interval_message(
                &o.signed_nonce.unwrap_or(nonce),
                &[0; 32],
                &[1; 32],
            ))
            .to_bytes();
        if o.bad_signature {
            signature[40] ^= 1;
        }
        AttestationDoc {
            interval: Some(IntervalProof {
                key: hex::encode(public),
                quote_nonce: hex::encode(quote_nonce),
                issued_at,
                signature: hex::encode(signature),
            }),
            ..mock_doc(report, None)
        }
    }

    async fn check_interval(doc: &AttestationDoc, nonce: [u8; 32]) -> eyre::Result<()> {
        let interval = doc.interval.as_ref().expect("an interval answer");
        verify_interval(
            doc,
            interval,
            &nonce,
            &[0; 32],
            &[1; 32],
            &mock_policy(),
            NOW,
        )
        .await
    }

    /// An interval answer verifies for the nonce its key signed, under a
    /// quote that binds that key, the transport key and the time, and within
    /// the age a verifier takes; each other answer is refused.
    #[tokio::test]
    async fn an_interval_answer_is_refused_unless_signed_bound_and_fresh() {
        let nonce = [2; 32];
        let ok = interval_doc(nonce, NOW - 10, &Interval::default());
        check_interval(&ok, nonce)
            .await
            .expect("a fresh, signed, bound answer");

        let refused = |doc: AttestationDoc, why: &'static str| async move {
            let e = check_interval(&doc, nonce).await.expect_err(why);
            assert!(format!("{e:#}").contains(why), "{e:#} names {why}");
        };
        refused(
            interval_doc(
                nonce,
                NOW,
                &Interval {
                    signed_nonce: Some([9; 32]),
                    ..Interval::default()
                },
            ),
            "did not sign this nonce",
        )
        .await;
        refused(
            interval_doc(
                nonce,
                NOW - INTERVAL_QUOTE_MAX_AGE_SECS - 1,
                &Interval::default(),
            ),
            "old, more than",
        )
        .await;
        refused(
            interval_doc(
                nonce,
                NOW + INTERVAL_QUOTE_MAX_SKEW_SECS + 1,
                &Interval::default(),
            ),
            "ahead of this clock",
        )
        .await;
        refused(
            interval_doc(
                nonce,
                NOW,
                &Interval {
                    bound_key: Some([3; 32]),
                    ..Interval::default()
                },
            ),
            "does not bind",
        )
        .await;
        refused(
            interval_doc(
                nonce,
                NOW,
                &Interval {
                    bad_signature: true,
                    ..Interval::default()
                },
            ),
            "did not sign this nonce",
        )
        .await;
        // The quote binds `issuedAt`: an answer that names another time fails it.
        let mut redated = interval_doc(nonce, NOW - 400, &Interval::default());
        if let Some(i) = redated.interval.as_mut() {
            i.issued_at = NOW;
        }
        refused(redated, "does not bind").await;
    }

    /// `verify` takes either form: a document without `interval` (a node of an
    /// earlier release) is the per-request quote, checked as before, and an
    /// interval document never carries a KMS record.
    #[tokio::test]
    async fn verify_takes_the_per_request_form_and_the_interval_form() {
        let nonce = [2; 32];
        let old = mock_doc(report_data(&nonce, &[0; 32], &[1; 32]), None);
        assert_eq!(verify(&old, &nonce, &mock_policy()).await.unwrap(), [1; 32]);

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let fresh = interval_doc(nonce, now, &Interval::default());
        assert_eq!(
            verify(&fresh, &nonce, &mock_policy()).await.unwrap(),
            [1; 32]
        );
        assert!(verify(&fresh, &[4; 32], &mock_policy()).await.is_err());
        let with_kms = AttestationDoc {
            kms: Some(KmsKeys::default()),
            ..fresh
        };
        assert!(verify(&with_kms, &nonce, &mock_policy()).await.is_err());
    }

    /// A verifier that requires a fresh quote (a node judging a peer) takes the
    /// per-request form and refuses an interval answer, however valid.
    #[tokio::test]
    async fn a_fresh_quote_policy_refuses_an_interval_answer() {
        let peer = Policy {
            require_fresh_quote: true,
            ..mock_policy()
        };
        let nonce = [2; 32];
        let per_request = mock_doc(report_data(&nonce, &[0; 32], &[1; 32]), None);
        assert_eq!(verify(&per_request, &nonce, &peer).await.unwrap(), [1; 32]);

        let interval = interval_doc(nonce, unix_now(), &Interval::default());
        assert_eq!(
            verify(&interval, &nonce, &mock_policy()).await.unwrap(),
            [1; 32]
        );
        let e = verify(&interval, &nonce, &peer)
            .await
            .expect_err("a peer takes no interval answer");
        assert!(format!("{e:#}").contains("own nonce"), "{e:#}");
    }
}
