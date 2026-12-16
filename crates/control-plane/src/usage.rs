//! Who an app's usage is billed to, as the system's quotas count it.
//!
//! Spec: [Quotas](https://calimero-network.github.io/core/protocol/limits/#quotas).

use crate::types::AppRecord;

/// The organization an app belongs to, in a payer's form: its id.
#[must_use]
pub fn app_org(app: &AppRecord) -> String {
    app.org.clone()
}

/// A deployment owner in [`app_org`]'s form: an organization's id, or `account:{id}` (`:` is
/// not base64url, so it never collides with an organization's id).
#[must_use]
pub fn deployer_payer(owner: &crate::system::Deployer) -> String {
    match owner {
        crate::system::Deployer::Org(org) => org.clone(),
        crate::system::Deployer::Account(account) => format!("account:{account}"),
    }
}

/// The key under which `customer`'s share of `developer`'s pool is counted in `payer_file_bytes`
/// and in the queue's load (`\0` is not in an organization's id or `account:{id}`).
#[must_use]
pub fn share_key(developer: &str, customer: &str) -> String {
    format!("{developer}\0{customer}")
}
