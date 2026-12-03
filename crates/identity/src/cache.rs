//! Verified session tokens, by the SHA-256 of the token, until they expire: a
//! token checked once costs a hash and a lookup on every later request, not a
//! signature verification (a hybrid one is about three times an Ed25519 one).
//!
//! Spec: [Sessions](https://calimero-network.github.io/core/protocol/identities/#sessions).

use std::collections::HashMap;
use std::sync::Mutex;

use crate::{sha256, SessionClaims, TokenVersion};

/// The most verified tokens a cache holds. Past it, expired ones are dropped
/// first, then the one that expires soonest.
pub const MAX_VERIFIED_SESSIONS: usize = 16 * 1024;

/// What a cache holds of a token it was told verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub claims: SessionClaims,
    pub version: TokenVersion,
    /// The issuer's Ed25519 receipt key the token verified under: a hit holds
    /// only while the issuer's attested key is still this one.
    pub key: [u8; 32],
}

/// Verified tokens by hash, at most [`MAX_VERIFIED_SESSIONS`].
#[derive(Debug, Default)]
pub struct VerifiedSessions {
    held: Mutex<HashMap<[u8; 32], Verified>>,
}

impl VerifiedSessions {
    /// What `token` verified as, if it did and has not expired by `now`.
    #[must_use]
    pub fn get(&self, token: &str, now: u64) -> Option<Verified> {
        let hash = sha256(token.as_bytes());
        let held = self.held.lock().ok()?;
        held.get(&hash)
            .filter(|v| v.claims.expires_at > now)
            .cloned()
    }

    /// Keep `verified` for `token` until its expiry.
    pub fn insert(&self, token: &str, verified: Verified, now: u64) {
        let hash = sha256(token.as_bytes());
        let Ok(mut held) = self.held.lock() else {
            return;
        };
        if held.len() >= MAX_VERIFIED_SESSIONS && !held.contains_key(&hash) {
            held.retain(|_, v| v.claims.expires_at > now);
            if held.len() >= MAX_VERIFIED_SESSIONS {
                let soonest = held
                    .iter()
                    .min_by_key(|(_, v)| v.claims.expires_at)
                    .map(|(k, _)| *k);
                if let Some(k) = soonest {
                    let _gone = held.remove(&k);
                }
            }
        }
        let _prev = held.insert(hash, verified);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl VerifiedSessions {
        fn len(&self) -> usize {
            self.held.lock().unwrap().len()
        }
    }

    fn verified(expires_at: u64) -> Verified {
        Verified {
            claims: SessionClaims {
                account: "a".into(),
                session: "s".into(),
                expires_at,
                passkey: None,
                app: None,
                origin: None,
                registration: String::new(),
                node: 1,
                key: String::new(),
            },
            version: TokenVersion::V3,
            key: [1; 32],
        }
    }

    #[test]
    fn a_verified_token_is_held_until_it_expires_and_the_cache_stays_bounded() {
        let cache = VerifiedSessions::default();
        cache.insert("t", verified(100), 1);
        assert_eq!(cache.get("t", 99), Some(verified(100)));
        assert_eq!(cache.get("t", 100), None, "expired");
        assert_eq!(cache.get("u", 1), None, "never verified");
        for i in 0..MAX_VERIFIED_SESSIONS + 10 {
            cache.insert(&format!("x{i}"), verified(1_000 + i as u64), 1);
        }
        assert_eq!(cache.len(), MAX_VERIFIED_SESSIONS);
        // The soonest to expire made room; the newest is held.
        assert_eq!(cache.get("x0", 1), None);
        assert!(cache
            .get(&format!("x{}", MAX_VERIFIED_SESSIONS + 9), 1)
            .is_some());
    }
}
