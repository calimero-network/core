//! System commands for a deployment's gate keys, and the admission a sign-up carries.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//!
//! This area owns its table ([`Admissions`]): the gate keys registered on each deployment.
//! An admission's nonce, once spent, is a used proof ([`SystemState::used_proofs`]), kept
//! until the admission expires.
//!
//! Spec: [Admissions](https://calimero-network.github.io/core/protocol/governance/#admissions)
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "an area reads the items of `system.rs`, as the others do"
)]
use super::*;

/// The admissions area's table. [`SystemState`] holds it flattened (`admissions`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Admissions {
    /// The gate keys each deployment's managers registered (`AddGateKey`), by deployment id,
    /// then the key (base64url of an Ed25519 public key): the keys whose admissions a sign-up
    /// through it may carry ([`verify_admission`]). At most
    /// [`MAX_GATE_KEYS_PER_DEPLOYMENT`] each. Left out when empty, so state from before reads
    /// and writes as it did.
    #[serde(
        rename = "deploymentGateKeys",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub gate_keys: TrackedMap<String, BTreeMap<String, GateKey>>,
}

impl Admissions {
    /// Read `store`: the gate keys as it holds them ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.gate_keys = TrackedMap::load(store, "deployment_gate_keys");
    }

    /// Hand the gate keys' changed keys to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.gate_keys.flush("deployment_gate_keys", store);
    }

    /// Every gate key's row, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.gate_keys.write_all("deployment_gate_keys", out);
    }
}

/// A gate key registered on a deployment: who registered it, when, and the name its managers
/// gave it.
///
/// Spec: [Admissions](https://calimero-network.github.io/core/protocol/governance/#admissions)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateKey {
    /// A name for the gate (`captcha`, `email`), at most `MAX_GATE_KEY_LABEL_CHARS`; left
    /// out when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub added_by: AccountId,
    /// Unix seconds.
    pub added_at: u64,
}

/// An admission: a gate's statement that a sign-up through `deployment` with the passkey
/// whose public key is `passkey_key` may go ahead, until `expires_at`, once (`nonce`), signed
/// by `gate_key` over [`crate::proof::admission_message`]. Carried by `register/finish` and
/// `CreateAccount::admission`.
///
/// Spec: [Admissions](https://calimero-network.github.io/core/protocol/governance/#admissions)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GateAdmission {
    pub deployment: String,
    /// The new passkey's public key as the cluster keeps it (`Credential::public_key`): the
    /// base64url of the uncompressed P-256 point (ES256) or of the Ed25519 key (EdDSA).
    pub passkey_key: String,
    /// Unix seconds.
    pub expires_at: u64,
    /// Base64url of `MIN_ADMISSION_NONCE_BYTES` to `MAX_ADMISSION_NONCE_BYTES` random
    /// bytes.
    pub nonce: String,
    /// The gate key that signed it (base64url, 32 bytes): one registered on `deployment`.
    pub gate_key: String,
    /// Base64url of the Ed25519 signature over [`crate::proof::admission_message`].
    pub signature: String,
}

/// The most gate keys one deployment registers.
pub const MAX_GATE_KEYS_PER_DEPLOYMENT: usize = 8;
/// The longest name a gate key is given, in characters.
pub const MAX_GATE_KEY_LABEL_CHARS: usize = 64;
/// The longest an admission lasts: its expiry is at most this far past the sign-up's time
/// (and [`crate::proof::HOLDER_PROOF_SKEW_SECS`] for the gate's clock), so a spent nonce is
/// kept no longer.
pub const MAX_ADMISSION_SECS: u64 = 15 * 60;
/// The fewest random bytes an admission's nonce holds.
pub const MIN_ADMISSION_NONCE_BYTES: usize = 16;
/// The most random bytes an admission's nonce holds.
pub const MAX_ADMISSION_NONCE_BYTES: usize = 32;
/// The longest text field of an admission (its deployment, keys, nonce and signature), in
/// bytes: past every well-formed value.
pub const MAX_ADMISSION_FIELD_BYTES: usize = 128;

// This area's refusals.

/// A sign-up through a deployment that admits only through its gate, without a valid
/// admission.
pub const ADMISSION_REQUIRED: Rejection = Rejection::new(
    RejectionKind::AdmissionRequired,
    "this deployment admits new accounts through its gate first",
);
/// A gate key that is not base64url of 32 bytes.
const BAD_GATE_KEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a gate key is an Ed25519 public key: 32 bytes, base64url",
);
/// A gate key's name past `MAX_GATE_KEY_LABEL_CHARS`.
const BAD_GATE_KEY_LABEL: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a gate key's name is at most 64 characters",
);
/// A gate key the deployment registered already.
const GATE_KEY_EXISTS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this gate key is registered on the deployment already",
);
/// A removal of a gate key the deployment does not have.
pub const NO_SUCH_GATE_KEY: Rejection = Rejection::new(
    RejectionKind::NotFound,
    "no such gate key on this deployment",
);

/// A refusal of an admission: `403 ADMISSION_REQUIRED`, saying why.
fn refused(why: &'static str) -> Rejection {
    Rejection::new(RejectionKind::AdmissionRequired, why)
}

/// What a manager consents to when registering a gate key (`deployment:{id} /
/// __add_gate_key`): the key and its name.
#[must_use]
pub fn gate_key_args(key: &str, label: &str) -> Value {
    json!({ "key": key, "label": label })
}

/// Whether `key` is a gate key a deployment registers: base64url of 32 bytes.
///
/// # Errors
/// `400 REJECTED` otherwise.
pub fn check_gate_key(key: &str, label: &str) -> Result<(), Rejection> {
    let raw = (key.len() <= MAX_ADMISSION_FIELD_BYTES)
        .then(|| calimero_identity::from_b64url(key).ok())
        .flatten();
    if raw.is_none_or(|raw| raw.len() != 32) {
        return Err(BAD_GATE_KEY);
    }
    if label.len() > 4 * MAX_GATE_KEY_LABEL_CHARS
        || label.chars().count() > MAX_GATE_KEY_LABEL_CHARS
        || label.chars().any(char::is_control)
    {
        return Err(BAD_GATE_KEY_LABEL);
    }
    Ok(())
}

/// The public key of `passkey` as an admission names it ([`GateAdmission::passkey_key`]).
#[must_use]
pub fn passkey_key(passkey: &calimero_identity::PublicKey) -> &str {
    match passkey {
        calimero_identity::PublicKey::Es256(k) | calimero_identity::PublicKey::EdDsa(k) => k,
    }
}

/// Check `admission` for a sign-up through `deployment` with the passkey whose public key is
/// `passkey` at `at` (Unix seconds: the entry's own time where it applies, the node's clock
/// in the API): signed by a gate key registered on that deployment, naming this deployment
/// and this passkey, not expired and its nonce not spent. Changes nothing: the sign-up that
/// takes it spends its nonce (`spend_admission`).
///
/// The sign-up path calls it wherever a deployment admits only through its gate: where
/// `CreateAccount` applies, and in `register/finish` before it is proposed.
///
/// # Errors
/// `403 ADMISSION_REQUIRED`, saying why: none presented, a malformed one, another
/// deployment's or passkey's, a key the deployment does not trust, a signature that does not
/// verify, expired, or lasting longer than [`MAX_ADMISSION_SECS`], or spent.
pub fn verify_admission(
    state: &SystemState,
    deployment: &str,
    passkey: &str,
    admission: Option<&GateAdmission>,
    at: u64,
) -> Result<(), Rejection> {
    let Some(a) = admission else {
        return Err(ADMISSION_REQUIRED);
    };
    check_admission_shape(a)?;
    if a.deployment != deployment {
        return Err(refused("the admission is for another deployment"));
    }
    if a.passkey_key != passkey {
        return Err(refused("the admission is for another passkey"));
    }
    let trusted = state
        .admissions
        .gate_keys
        .get(deployment)
        .is_some_and(|keys| keys.contains_key(&a.gate_key));
    if !trusted {
        return Err(refused(
            "the admission is not from a gate this deployment trusts",
        ));
    }
    let message =
        crate::proof::admission_message(&a.deployment, &a.passkey_key, a.expires_at, &a.nonce);
    crate::proof::verify_admission_signature(&a.gate_key, &message, &a.signature)
        .map_err(refused)?;
    // A spent nonce is forgotten once its admission expires: one that expired by the last
    // time proofs were forgotten may be a forgotten one presented again.
    if at >= a.expires_at || a.expires_at <= *state.proofs_forgotten_through {
        return Err(refused("the admission has expired: ask the gate again"));
    }
    let longest = at
        .saturating_add(MAX_ADMISSION_SECS)
        .saturating_add(crate::proof::HOLDER_PROOF_SKEW_SECS);
    if a.expires_at > longest {
        return Err(refused("an admission lasts at most 15 minutes"));
    }
    if state
        .used_proofs
        .contains_key(&crate::proof::admission_used(&a.deployment, &a.nonce))
    {
        return Err(refused("the admission was used already"));
    }
    Ok(())
}

/// Every field of `a` within its bound, and its nonce of the size it must be.
fn check_admission_shape(a: &GateAdmission) -> Result<(), Rejection> {
    let fields = [
        &a.deployment,
        &a.passkey_key,
        &a.nonce,
        &a.gate_key,
        &a.signature,
    ];
    if fields
        .iter()
        .any(|f| f.is_empty() || f.len() > MAX_ADMISSION_FIELD_BYTES || f.contains('\0'))
    {
        return Err(refused("a malformed admission"));
    }
    let nonce = calimero_identity::from_b64url(&a.nonce)
        .map_err(|_| refused("the admission's nonce is not base64url"))?;
    if !(MIN_ADMISSION_NONCE_BYTES..=MAX_ADMISSION_NONCE_BYTES).contains(&nonce.len()) {
        return Err(refused("an admission's nonce is 16 to 32 bytes"));
    }
    Ok(())
}

/// Record `admission`'s nonce spent, until it expires: a copy of it admits no one on any
/// node. Called by the sign-up that [`verify_admission`] admitted, once it applies.
pub(super) fn spend_admission(state: &mut SystemState, admission: &GateAdmission) {
    let used = crate::proof::admission_used(&admission.deployment, &admission.nonce);
    let _new = state.used_proofs.insert(used, Some(admission.expires_at));
}

/// Judge the proof a command of this area carries ([`super::authorize`]): a manager's passkey
/// consent over the change, on the deployment.
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::AddGateKey {
            deployment,
            key,
            label,
            actor,
            consent,
            ..
        } => deployments::manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__add_gate_key",
            &|args| *args == gate_key_args(key, label),
        ),
        SystemCmd::RemoveGateKey {
            deployment,
            key,
            actor,
            consent,
            ..
        } => deployments::manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__remove_gate_key",
            &|args| args["key"] == json!(key),
        ),
        _ => Ok(None),
    }
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::AddGateKey {
            deployment,
            key,
            label,
            actor,
            at,
            standings,
            ..
        } => add_gate_key(
            state,
            deployment,
            (key, label),
            (&actor, &SystemState::judged_orgs(standings)),
            at,
        ),
        SystemCmd::RemoveGateKey {
            deployment,
            key,
            actor,
            standings,
            ..
        } => remove_gate_key(
            state,
            deployment,
            &key,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached admissions::apply"),
    }
}

/// What `AddGateKey` and `RemoveGateKey` answer: the deployment's gate keys after.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateKeys {
    pub deployment: String,
    pub gate_keys: BTreeMap<String, GateKey>,
}

/// Register a gate key on a deployment: a manager of it, a well-formed key it does not hold
/// yet, within [`MAX_GATE_KEYS_PER_DEPLOYMENT`].
fn add_gate_key(
    state: &mut SystemState,
    deployment: String,
    (key, label): (String, String),
    (actor, extra): (&str, &BTreeMap<OrgId, Org>),
    at: u64,
) -> Result<Value, Rejection> {
    let _managed = deployments::managed_deployment(state, &deployment, actor, extra)?;
    check_gate_key(&key, &label)?;
    let mut keys = state
        .admissions
        .gate_keys
        .get(&deployment)
        .cloned()
        .unwrap_or_default();
    if keys.contains_key(&key) {
        return Err(GATE_KEY_EXISTS);
    }
    if keys.len() >= MAX_GATE_KEYS_PER_DEPLOYMENT {
        return Err(Rejection::quota("gate keys on this deployment"));
    }
    let _prev = keys.insert(
        key,
        GateKey {
            label,
            added_by: actor.to_owned(),
            added_at: at,
        },
    );
    let _prev = state
        .admissions
        .gate_keys
        .insert(deployment.clone(), keys.clone());
    Ok(json!(GateKeys {
        deployment,
        gate_keys: keys
    }))
}

/// Remove a gate key from a deployment: a manager of it. Admissions the key signed admit
/// no one from then on.
fn remove_gate_key(
    state: &mut SystemState,
    deployment: String,
    key: &str,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let _managed = deployments::managed_deployment(state, &deployment, actor, extra)?;
    let mut keys = state
        .admissions
        .gate_keys
        .get(&deployment)
        .cloned()
        .unwrap_or_default();
    if keys.remove(key).is_none() {
        return Err(NO_SUCH_GATE_KEY);
    }
    if keys.is_empty() {
        let _gone = state.admissions.gate_keys.remove(&deployment);
    } else {
        let _prev = state
            .admissions
            .gate_keys
            .insert(deployment.clone(), keys.clone());
    }
    Ok(json!(GateKeys {
        deployment,
        gate_keys: keys
    }))
}
