//! Export grants: a run's grant for one caller to export one sealed file for a few minutes
//! ([Export grants](https://calimero-network.github.io/core/protocol/blobs/#export-grants)).
//!
//! A grant is `<expires_ms>.<base64url HMAC>`, the HMAC under a key derived from the cluster
//! key over the app, the file, the holder (`account:<id>` or `key:<id>`) and the expiry, so any
//! node of the cluster checks it and no other cluster's does. It names no revocation count:
//! it lasts at most [`calimero_app_host::MAX_EXPORT_GRANT_SECS`].

use ring::hmac;

use crate::backup::tag;

/// The longest token a request may name; anything longer is refused before any work.
pub const MAX_EXPORT_GRANT_BYTES: usize = 128;

/// The key export grants are signed under, derived from the cluster key.
#[must_use]
pub fn export_grant_key(cluster_key: &[u8; 32]) -> [u8; 32] {
    tag(cluster_key, "calimero.file-export-grants.v1")
}

/// What a grant signs: each part length-prefixed, so no two grants sign the same bytes.
fn message(app_id: &str, file: &[u8; 32], holder: &str, expires_ms: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(app_id.len() + holder.len() + 56);
    for part in [app_id.as_bytes(), file.as_slice(), holder.as_bytes()] {
        out.extend_from_slice(&(part.len() as u32).to_be_bytes());
        out.extend_from_slice(part);
    }
    out.extend_from_slice(&expires_ms.to_be_bytes());
    out
}

/// A grant for `holder` to export file `file` of `app_id` until `expires_ms` (app time).
#[must_use]
pub fn export_grant(
    key: &[u8; 32],
    app_id: &str,
    file: &[u8; 32],
    holder: &str,
    expires_ms: u64,
) -> String {
    let mac = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key),
        &message(app_id, file, holder, expires_ms),
    );
    format!("{expires_ms}.{}", calimero_identity::b64url(mac.as_ref()))
}

/// Whether `token` lets `holder` export file `file` of `app_id` at `now_ms` (app time).
#[must_use]
pub fn export_grant_holds(
    key: &[u8; 32],
    app_id: &str,
    file: &[u8; 32],
    holder: &str,
    token: &str,
    now_ms: u64,
) -> bool {
    if token.len() > MAX_EXPORT_GRANT_BYTES {
        return false;
    }
    let Some((expires, mac)) = token.split_once('.') else {
        return false;
    };
    let Ok(expires_ms) = expires.parse::<u64>() else {
        return false;
    };
    if now_ms > expires_ms {
        return false;
    }
    let Ok(mac) = calimero_identity::from_b64url(mac) else {
        return false;
    };
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, key),
        &message(app_id, file, holder, expires_ms),
        &mac,
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grant holds for its app, file and holder until it expires, under this cluster's key
    /// only; moving its expiry, or naming another app, file or holder, breaks it.
    #[test]
    fn a_grant_holds_only_for_what_it_names_until_it_expires() {
        let key = export_grant_key(&[1; 32]);
        let t = export_grant(&key, "app", &[2; 32], "account:alice", 1_000);
        let holds = |key: &[u8; 32], app, file: &[u8; 32], holder, t: &str, now| {
            export_grant_holds(key, app, file, holder, t, now)
        };
        assert!(holds(&key, "app", &[2; 32], "account:alice", &t, 1_000));
        assert!(
            !holds(&key, "app", &[2; 32], "account:alice", &t, 1_001),
            "expired"
        );
        assert!(
            !holds(&key, "other", &[2; 32], "account:alice", &t, 0),
            "another app"
        );
        assert!(
            !holds(&key, "app", &[3; 32], "account:alice", &t, 0),
            "another file"
        );
        assert!(
            !holds(&key, "app", &[2; 32], "account:bob", &t, 0),
            "another holder"
        );
        assert!(
            !holds(&key, "app", &[2; 32], "key:alice", &t, 0),
            "a key of the holder"
        );
        let moved = t.replacen("1000", "9000", 1);
        assert!(
            !holds(&key, "app", &[2; 32], "account:alice", &moved, 0),
            "moved expiry"
        );
        let other = export_grant_key(&[9; 32]);
        assert!(
            !holds(&other, "app", &[2; 32], "account:alice", &t, 0),
            "another cluster"
        );
        assert!(
            !holds(&key, "app", &[2; 32], "account:alice", "1000", 0),
            "no mac"
        );
        let long = format!("{t}{}", "A".repeat(MAX_EXPORT_GRANT_BYTES));
        assert!(
            !holds(&key, "app", &[2; 32], "account:alice", &long, 0),
            "too long"
        );
    }
}
