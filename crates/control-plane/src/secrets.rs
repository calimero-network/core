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
/// (`SystemState::deployment_secrets_of`). A name the release does not declare gets neither,
/// and one whose binding takes its value only from the deployment (`from: "deployment"`,
/// [`calimero_bundle::BundleSecret::takes_instance_value`]) never gets the instance's own,
/// even one set before the release restricted it.
///
/// Spec: [Who supplies the value](https://calimero-network.github.io/core/protocol/secrets/#who-supplies-the-value)
#[must_use]
pub fn run_secret_values<'s>(
    own: &'s InstanceSecrets,
    deployment: Option<&'s InstanceSecrets>,
    declared: &BTreeMap<String, calimero_bundle::BundleSecret>,
) -> BTreeMap<String, &'s SecretValue> {
    let own = own.iter().filter(|(name, _)| {
        declared
            .get(*name)
            .is_some_and(|d| d.takes_instance_value())
    });
    let mut out = BTreeMap::new();
    for (name, s) in own.chain(deployment.into_iter().flatten()) {
        if declared.contains_key(name) && !out.contains_key(name) {
            let _first = out.insert(name.clone(), &s.value);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use calimero_bundle::{BundleSecret, SecretFrom};

    use super::{run_secret_values, InstanceSecret, InstanceSecrets, SecretValue};

    fn held(pairs: &[(&str, &str)]) -> InstanceSecrets {
        pairs
            .iter()
            .map(|(name, value)| {
                let value = SecretValue((*value).to_owned());
                let secret = InstanceSecret {
                    fingerprint: value.fingerprint(),
                    value,
                    set_by: "account:a".to_owned(),
                    set_at: 1,
                };
                ((*name).to_owned(), secret)
            })
            .collect()
    }

    /// A binding restricted to the deployment never takes the instance's own value, even one
    /// it holds: the deployment's goes out, and without one nothing does (an operator's value
    /// is attached after this, `Node::outbound_for`). An unrestricted one takes the instance's
    /// own first, as before.
    #[test]
    fn a_binding_from_the_deployment_never_takes_the_instances_own_value() {
        let bound = BundleSecret::header("api.example.com", &["/"], "authorization", None);
        let declared = BTreeMap::from([
            ("OPEN".to_owned(), bound.clone()),
            (
                "DEPLOYED".to_owned(),
                BundleSecret {
                    from: Some(SecretFrom::Deployment),
                    ..bound
                },
            ),
        ]);
        let own = held(&[("OPEN", "own-open"), ("DEPLOYED", "own-deployed")]);
        let deployment = held(&[("OPEN", "dep-open"), ("DEPLOYED", "dep-deployed")]);
        let values = |deployment: Option<&InstanceSecrets>| {
            run_secret_values(&own, deployment, &declared)
                .into_iter()
                .map(|(name, v)| (name, v.0.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(
            values(Some(&deployment)),
            BTreeMap::from([
                ("DEPLOYED".to_owned(), "dep-deployed".to_owned()),
                ("OPEN".to_owned(), "own-open".to_owned()),
            ])
        );
        assert_eq!(
            values(None),
            BTreeMap::from([("OPEN".to_owned(), "own-open".to_owned())]),
            "no deployment: no value of the instance's own either"
        );
    }
}
