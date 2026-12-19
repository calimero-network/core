//! The cookie a node asks of an anonymous handshake while it is under load.
//!
//! Past a share of its handshake budget the node stops doing the Diffie-Hellman
//! for a handshake nobody has answered it for: it replies `503 busy` with
//! [`HANDSHAKE_COOKIE_HEADER`], an HMAC under a node-only key over the
//! handshake's bytes and the time window, and does the work when the client
//! sends the same bytes again with that cookie. A flood that never reads the
//! replies costs the node one MAC a request and never spends the budget.

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rand::Rng;
use ring::hmac;
use zeroize::Zeroizing;

/// The header a cookie travels in, on the busy reply and on the resent handshake:
/// `{window}.{hex HMAC-SHA256}`.
pub const HANDSHAKE_COOKIE_HEADER: &str = "x-calimero-handshake-cookie";
const COOKIE_LABEL: &[u8] = b"calimero.sealed.cookie.v1\0";
/// Seconds one window lasts; a cookie is good for its window and the next.
pub(crate) const COOKIE_WINDOW_SECS: u64 = 10;

/// The node's cookie key: random, in memory only, so a restart voids every cookie.
pub(crate) struct CookieKey(Zeroizing<[u8; 32]>);

impl CookieKey {
    pub(crate) fn random() -> Self {
        let mut key = Zeroizing::new([0u8; 32]);
        UnwrapErr(SysRng).fill_bytes(key.as_mut());
        Self(key)
    }

    fn message(window: u64, body: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(COOKIE_LABEL.len() + 8 + body.len());
        message.extend_from_slice(COOKIE_LABEL);
        message.extend_from_slice(&window.to_be_bytes());
        message.extend_from_slice(body);
        message
    }

    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, self.0.as_slice())
    }

    /// The cookie for the handshake `body`, in the window of `now_secs`.
    pub(crate) fn issue(&self, now_secs: u64, body: &[u8]) -> String {
        let window = now_secs / COOKIE_WINDOW_SECS;
        let tag = hmac::sign(&self.key(), &Self::message(window, body));
        format!("{window}.{}", hex::encode(tag.as_ref()))
    }

    /// The cookie's MAC and the second past which it is no longer good, if
    /// `header` is this node's cookie for `body` and its window is the current
    /// one or the one before.
    pub(crate) fn verify(
        &self,
        header: &str,
        body: &[u8],
        now_secs: u64,
    ) -> Option<([u8; 32], u64)> {
        let (window, mac) = header.split_once('.')?;
        let window: u64 = window.parse().ok()?;
        let current = now_secs / COOKIE_WINDOW_SECS;
        if window > current || current - window > 1 {
            return None;
        }
        if mac.len() != 2 * 32 {
            return None;
        }
        let mac: [u8; 32] = hex::decode(mac).ok()?.try_into().ok()?;
        hmac::verify(&self.key(), &Self::message(window, body), &mac).ok()?;
        Some((mac, (window + 2) * COOKIE_WINDOW_SECS))
    }
}

/// Whether `cookie` has the shape a node issues: a window of at most 20 digits,
/// a dot and a MAC in lower-case hex. A client echoes nothing else.
pub(crate) fn is_well_formed(cookie: &str) -> bool {
    let Some((window, mac)) = cookie.split_once('.') else {
        return false;
    };
    (1..=20).contains(&window.len())
        && window.bytes().all(|b| b.is_ascii_digit())
        && mac.len() == 64
        && mac.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_answers_its_own_handshake_within_two_windows() {
        let key = CookieKey::random();
        let body = b"handshake";
        let cookie = key.issue(1_000, body);
        assert!(key.verify(&cookie, body, 1_000).is_some());
        assert!(key
            .verify(&cookie, body, 1_000 + COOKIE_WINDOW_SECS)
            .is_some());
        assert!(key
            .verify(&cookie, body, 1_000 + 2 * COOKIE_WINDOW_SECS)
            .is_none());
        assert!(key
            .verify(&cookie, body, 1_000 - 2 * COOKIE_WINDOW_SECS)
            .is_none());
        assert!(key.verify(&cookie, b"another", 1_000).is_none());
        assert!(CookieKey::random().verify(&cookie, body, 1_000).is_none());
        assert!(key.verify("garbage", body, 1_000).is_none());
        assert!(is_well_formed(&cookie));
    }
}
