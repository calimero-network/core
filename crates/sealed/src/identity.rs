//! Who opened a sealed session, when the opener is a node.
//!
//! A client opens a session with Noise NK and stays anonymous: the node learns
//! nothing about it. A node calling a peer opens it with Noise IK instead
//! (handshake version [`IDENTIFIED_VERSION`]): it proves it holds the static
//! key it names, which is its own attested transport key. The server hands
//! that key to every request of the session as a [`PeerKey`] extension, so a
//! route can tell which attested node is calling.

use curve25519_dalek::montgomery::MontgomeryPoint;
use ring::hmac;
use zeroize::Zeroizing;

/// The handshake version byte of an identified session (Noise IK). Exchange
/// envelopes keep version 2 whichever handshake opened their session.
pub const IDENTIFIED_VERSION: u8 = 3;

/// A static X25519 key a node identifies itself with: the secret half of its
/// transport key, held in this process only.
#[derive(Clone)]
pub struct StaticKey {
    secret: Zeroizing<[u8; 32]>,
    public: [u8; 32],
}

impl StaticKey {
    pub(crate) fn from_secret(secret: &[u8; 32]) -> Self {
        Self {
            secret: Zeroizing::new(*secret),
            public: MontgomeryPoint::mul_base_clamped(*secret).0,
        }
    }

    #[must_use]
    pub const fn public(&self) -> [u8; 32] {
        self.public
    }

    pub(crate) fn secret(&self) -> &[u8; 32] {
        &self.secret
    }
}

impl core::fmt::Debug for StaticKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StaticKey")
            .field("public", &hex::encode(self.public))
            .finish_non_exhaustive()
    }
}

/// The static key the caller of an identified session proved it holds, set
/// by the server on every request opened in that session. Absent on a plain
/// request and on a session opened anonymously (Noise NK).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerKey(pub [u8; 32]);

/// The header on an identified handshake's `POST` that proves its caller is a
/// node of this cluster: `{unix seconds}.{hex HMAC-SHA256}` under the
/// cluster's [`PeerProofKey`], over a fixed label, the seconds (u64 BE) and
/// the handshake body. Only a proven handshake draws on the peers' own
/// handshake budget and lands among the peers' sessions; any other, the
/// version byte notwithstanding, is charged as an anonymous one. It rides
/// outside the body, so a node that does not read it serves the handshake as
/// before, and a client (Noise NK) never sends it.
pub const PEER_PROOF_HEADER: &str = "x-calimero-peer-proof";
const PEER_PROOF_LABEL: &[u8] = b"calimero.sealed.peer-proof.v1\0";
/// How far a proof's seconds may be from the server's clock. A proof outside
/// it is not refused, only charged as anonymous.
pub(crate) const PEER_PROOF_SKEW_SECS: u64 = 120;

/// The key a cluster's nodes prove to each other that an identified handshake
/// is a peer's ([`PEER_PROOF_HEADER`]): every node derives the same one from
/// the cluster key, which only attested nodes of the cluster hold.
#[derive(Clone)]
pub struct PeerProofKey(Zeroizing<[u8; 32]>);

impl PeerProofKey {
    #[must_use]
    pub fn new(key: [u8; 32]) -> Self {
        Self(Zeroizing::new(key))
    }

    fn message(unix_secs: u64, body: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(PEER_PROOF_LABEL.len() + 8 + body.len());
        message.extend_from_slice(PEER_PROOF_LABEL);
        message.extend_from_slice(&unix_secs.to_be_bytes());
        message.extend_from_slice(body);
        message
    }

    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, self.0.as_slice())
    }

    /// The [`PEER_PROOF_HEADER`] value for the handshake `body` sent at `unix_secs`.
    pub(crate) fn prove(&self, unix_secs: u64, body: &[u8]) -> String {
        let tag = hmac::sign(&self.key(), &Self::message(unix_secs, body));
        format!("{unix_secs}.{}", hex::encode(tag.as_ref()))
    }

    /// The proof's MAC, if `header` proves `body` under this key within
    /// [`PEER_PROOF_SKEW_SECS`] of `now_secs`, and the second past which it no
    /// longer would: the server remembers it until then, so a relay that saw
    /// it cannot spend it again.
    pub(crate) fn verify(
        &self,
        header: &str,
        body: &[u8],
        now_secs: u64,
    ) -> Option<([u8; 32], u64)> {
        let (secs, mac) = header.split_once('.')?;
        let secs: u64 = secs.parse().ok()?;
        if secs.abs_diff(now_secs) > PEER_PROOF_SKEW_SECS {
            return None;
        }
        let mac: [u8; 32] = hex::decode(mac).ok()?.try_into().ok()?;
        hmac::verify(&self.key(), &Self::message(secs, body), &mac).ok()?;
        Some((mac, secs.saturating_add(PEER_PROOF_SKEW_SECS)))
    }
}

impl core::fmt::Debug for PeerProofKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("PeerProofKey(..)")
    }
}

/// Seconds since the Unix epoch, by this machine's clock.
pub(crate) fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
