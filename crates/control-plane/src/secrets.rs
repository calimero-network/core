//! Secrets an app instance or its deployment holds in the system state: their values, which
//! nothing shows, and which of them a run of a release gets.
//!
//! Spec: [Secrets](https://calimero-network.github.io/core/protocol/secrets/).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A secret value. Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(pub String);

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretValue(…)")
    }
}

/// Most bytes of a secret's value: an instance's own, or its deployment's.
pub const MAX_SECRET_VALUE_BYTES: usize = 4096;

/// Why a value is refused that is not [`SecretValue::fits`].
pub const SECRET_VALUE_SIZE: &str = "a secret's value is 1 to 4096 bytes";

impl SecretValue {
    /// The first 16 hex digits of the value's SHA-256: what the routes answer and a
    /// consent names, to tell values apart without showing one.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut hex = self.digest();
        hex.truncate(16);
        hex
    }

    /// The value's whole SHA-256 in lowercase hex: what a signature over the value binds.
    #[must_use]
    pub fn digest(&self) -> String {
        hex::encode(calimero_identity::sha256(self.0.as_bytes()))
    }

    /// Whether it is 1 to [`MAX_SECRET_VALUE_BYTES`] bytes.
    #[must_use]
    pub fn fits(&self) -> bool {
        !self.0.is_empty() && self.0.len() <= MAX_SECRET_VALUE_BYTES
    }
}

/// An instance's own value of a declared secret (`rows::CSECRET`): the value, and what
/// the routes answer of it (never the value).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceSecret {
    pub value: SecretValue,
    /// The first 16 hex digits of the value's SHA-256, to tell values apart.
    pub fingerprint: String,
    /// `account:<id>`.
    pub set_by: String,
    /// Unix seconds.
    pub set_at: u64,
}

/// The instance's own secrets, by name.
pub type InstanceSecrets = BTreeMap<String, InstanceSecret>;

/// The values of the secrets a run's release binds: for each name the release declares,
/// the instance's own value, else the one its deployment's managers set
/// (`SystemState::deployment_secrets_of`). A name the release does not declare gets neither.
#[must_use]
pub fn run_secret_values<'s>(
    own: &'s InstanceSecrets,
    deployment: Option<&'s InstanceSecrets>,
    declared: &BTreeMap<String, calimero_bundle::BundleSecret>,
) -> BTreeMap<String, &'s SecretValue> {
    let mut out = BTreeMap::new();
    for (name, s) in own.iter().chain(deployment.into_iter().flatten()) {
        if declared.contains_key(name) && !out.contains_key(name) {
            let _first = out.insert(name.clone(), &s.value);
        }
    }
    out
}
