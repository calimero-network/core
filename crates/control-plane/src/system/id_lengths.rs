//! How long an id a command names may be. The node's own tables keep any
//! ([`super::rows::Store`]); a command that names a longer one is refused before it is logged.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/#quotas)

use serde_json::Value;

use super::{Rejection, RejectionKind, SystemCmd};

/// The longest passkey id a command names, as base64url (684 bytes raw): with it, the longest
/// key of the passkeys' table and its index is just `calimero_collections::store::MAX_SDK_KEY_BYTES`.
pub const MAX_PASSKEY_ID_BYTES: usize = 912;
/// The longest other id or name a command's own field holds: two fit one key, and a joint
/// account's name of 100 characters fits.
pub const MAX_ID_BYTES: usize = 400;

/// Fields of any length their own rules allow: no table looks one up.
const FREE_FORM: [&str; 3] = ["error", "metadata", "value"];
/// Fields that hold a passkey's id, wherever they stand in a command.
const PASSKEY_IDS: [&str; 5] = [
    "credential_id",
    "credentialId",
    "credential",
    "id",
    "passkey",
];
/// Fields that hold another id, wherever they stand in a command.
const IDS: [&str; 10] = [
    "account",
    "accountId",
    "app",
    "bundle",
    "deployment",
    "newOrg",
    "org",
    "package",
    "team",
    "version",
];

impl SystemCmd {
    /// Refuse a command a caller made that names an id over the limits above.
    ///
    /// # Errors
    /// `400 REJECTED`, naming the field.
    pub fn check_id_lengths(&self) -> Result<(), Rejection> {
        // What a node writes of rows it already holds must not be held up by one of them.
        if matches!(
            self,
            Self::SeedTenant { .. }
                | Self::SyncTenantMarks { .. }
                | Self::SyncTenantRoot { .. }
                | Self::MirrorTenant { .. }
                | Self::FinishAccountChange { .. }
        ) {
            return Ok(());
        }
        // A command that does not serialize is refused where it is encoded.
        let Ok(cmd) = serde_json::to_value(self) else {
            return Ok(());
        };
        cmd.get("args")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .try_for_each(|(field, value)| check(field, value, true))
    }
}

/// Check `value` of `field`, and what it holds; `own` for a field of the command itself.
fn check(field: &str, value: &Value, own: bool) -> Result<(), Rejection> {
    if FREE_FORM.contains(&field) {
        return Ok(());
    }
    match value {
        Value::String(id) => {
            let max = if PASSKEY_IDS.contains(&field) {
                MAX_PASSKEY_ID_BYTES
            } else if own || IDS.contains(&field) {
                MAX_ID_BYTES
            } else {
                return Ok(());
            };
            within(field, id, max)
        }
        Value::Array(items) => items.iter().try_for_each(|item| check(field, item, own)),
        // A map's own keys may be ids too, a passkey's among them.
        Value::Object(fields) => fields.iter().try_for_each(|(f, v)| {
            within(field, f, MAX_PASSKEY_ID_BYTES)?;
            check(f, v, false)
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

fn within(field: &str, id: &str, max: usize) -> Result<(), Rejection> {
    if key_bytes(id) <= max {
        return Ok(());
    }
    Err(Rejection::with(
        RejectionKind::Rejected,
        format!("{field} is longer than {max} bytes"),
    ))
}

/// The bytes `id` takes in a row's key, where a NUL is written as two.
fn key_bytes(id: &str) -> usize {
    id.len() + id.bytes().filter(|b| *b == 0).count()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use calimero_collections::store::MAX_SDK_KEY_BYTES;
    use serde_json::json;

    use super::*;
    use crate::system::rows::{MemGroup, Store};
    use crate::system::SystemState;

    /// The longest key of the rows that keep passkey `id` of an account.
    fn longest_key(id: &str) -> usize {
        let group = MemGroup::new(1);
        let mut state = SystemState::default();
        state.attach(Store::new(Arc::new(group.clone())));
        let account = calimero_identity::b64url(&[7; 32]);
        let _new = (state.accounts.credentials).insert(id.to_owned(), account);
        let mut tx = group.tx();
        state.flush(&mut tx);
        tx.commit();
        group.rows().iter().map(|(k, _)| k.len()).max().unwrap()
    }

    #[test]
    fn the_longest_passkey_id_fills_one_key() {
        let id = "A".repeat(MAX_PASSKEY_ID_BYTES);
        assert_eq!(longest_key(&id), MAX_SDK_KEY_BYTES);
        let raw = calimero_identity::b64url(&[7; 684]);
        assert_eq!(raw.len(), MAX_PASSKEY_ID_BYTES);
        let nuls = "\0".repeat(MAX_PASSKEY_ID_BYTES / 2);
        assert_eq!(key_bytes(&nuls), MAX_PASSKEY_ID_BYTES);
        assert_eq!(longest_key(&nuls), MAX_SDK_KEY_BYTES);
    }

    fn check_json(cmd: Value) -> Result<(), String> {
        let cmd: SystemCmd = serde_json::from_value(cmd).unwrap();
        cmd.check_id_lengths().map_err(|e| e.message().to_owned())
    }

    /// A field of the command itself, one in a list, a nested id and a passkey's id wherever it
    /// stands are held to their limits; a free-form value is not.
    #[test]
    fn every_id_of_a_command_is_held_to_its_limit() {
        let id = |n: usize| "a".repeat(n);
        let consent = |passkey: String| {
            json!({
                "subject": "org:o", "method": "__set_org_role", "args": id(5_000), "nonce": "n",
                "assertion": {
                    "credentialId": passkey, "authenticatorData": id(5_000),
                    "clientDataJson": id(5_000), "signature": id(5_000),
                },
            })
        };
        let role = |account: String, consent: Value| {
            json!({ "op": "setOrgRole", "args": {
                "org": "o", "account": account, "role": "admin", "actor": "a", "consent": consent,
            }})
        };
        let teams = |team: String| {
            json!({ "op": "removeTeamMembers", "args": {
                "org": "o", "account": "a", "teams": ["t", team], "actor": "a", "consent": null,
            }})
        };
        let rows = |team: String| {
            json!({ "op": "setTeamMembers", "args": {
                "org": "o", "account": "a", "teams": [{ "team": team }], "actor": "a",
                "consent": null,
            }})
        };
        let target = |app: String, version: String| {
            json!({ "op": "approveUpgrade", "args": {
                "app_id": "a", "package": "p", "version": "1.0.0",
                "targets": { app: { "package": "p", "version": version } },
                "class": { "class": "red" }, "actor": "a", "at": 1, "consent": null,
            }})
        };
        let metadata = |value: Value| {
            json!({ "op": "setOrgMetadata", "args": {
                "org": "o", "metadata": value, "actor": "a",
            }})
        };
        for ok in [
            role(id(MAX_ID_BYTES), consent(id(MAX_PASSKEY_ID_BYTES))),
            teams(id(MAX_ID_BYTES)),
            rows(id(MAX_ID_BYTES)),
            target(id(MAX_PASSKEY_ID_BYTES), id(MAX_ID_BYTES)),
            metadata(json!(id(10_000))),
            metadata(json!({ "account": id(10_000) })),
        ] {
            assert_eq!(check_json(ok), Ok(()));
        }
        for (field, long) in [
            ("account", role(id(MAX_ID_BYTES + 1), Value::Null)),
            (
                "account",
                role("\0".repeat(MAX_ID_BYTES / 2 + 1), Value::Null),
            ),
            (
                "credentialId",
                role(id(1), consent(id(MAX_PASSKEY_ID_BYTES + 1))),
            ),
            ("teams", teams(id(MAX_ID_BYTES + 1))),
            ("team", rows(id(MAX_ID_BYTES + 1))),
            ("version", target(id(1), id(MAX_ID_BYTES + 1))),
            ("targets", target(id(MAX_PASSKEY_ID_BYTES + 1), id(1))),
        ] {
            let why = check_json(long).unwrap_err();
            assert!(why.starts_with(&format!("{field} is longer than")), "{why}");
        }
    }

    /// What a node writes of the rows it holds is never held up by one of them.
    #[test]
    fn a_nodes_own_sync_is_not_held_to_the_limit() {
        let sync = json!({ "op": "syncTenantMarks", "args": { "org": "a".repeat(5_000) } });
        assert_eq!(check_json(sync), Ok(()));
    }
}
