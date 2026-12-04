//! Who an app's usage is billed to, as the system's quotas count it.
//!
//! Spec: [Quotas](https://calimero-network.github.io/core/protocol/limits/#quotas).

use crate::types::AppRecord;

/// Who an app's usage is billed to: its organization's id.
#[must_use]
pub fn payer(app: &AppRecord) -> String {
    app.org.clone()
}
