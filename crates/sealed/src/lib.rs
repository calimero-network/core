//! The sealed transport: HTTP requests encrypted end to end to an attested
//! node's in-memory X25519 transport key, so TLS that ends outside the
//! enclave (a load balancer, a proxy) never sees them.
//!
//! Wire format v2, byte-compatible with mero-js `src/sealed/`:
//!
//! ```text
//! handshake   Noise_NK_25519_AESGCM_SHA256, prologue "calimero/sealed-http/v2"
//!   request   POST /sealed/handshake   0x02 || transport_pk || Noise message 1
//!   response  0x02 || Noise message 2 (payload = session_id(16) || lifetime secs, u32 BE)
//! identified  0x03 instead of 0x02, Noise_IK_25519_AESGCM_SHA256: a node calling a
//!             peer proves its own transport key (peers only; clients stay on NK);
//!             outer header x-calimero-peer-proof = secs "." hex HMAC(peer proof key,
//!             label || secs || body) admits it to the peers' handshake budget
//! exchange    POST /sealed
//!   header    0x02 || session_id(16) || request_id (u64 BE; from 1, each used once)
//!   request   header || AES-256-GCM(req key, nonce = request_id || 0u32, aad = header, inner)
//!   response  frames: u32 BE length || AES-256-GCM(resp key, nonce = request_id || index, aad = header, kind || data)
//!   inner     u32 BE head length || head (JSON) || body
//! renewal     inner POST /sealed/renew in a live session, body = a handshake
//!             request, answered inside it with the handshake reply
//! resend      after a `409 unknown_session` (in the clear, so possibly forged), the
//!             client sends the request once more in a new session with the inner
//!             header x-calimero-sealed-resend-of: hex(session_id) "." request_id "."
//!             hex(AES-256-GCM tag of nothing, old req key, nonce = request_id ||
//!             0xFFFFFFFF, aad = "calimero.sealed.resend.v1\0" || session_id));
//!             the node runs it only if the original cannot have run
//! ```
//!
//! Nodes up to 1.0.0-rc.24 served the two at `/sealed/v2/handshake` and
//! `/sealed/v2`; those paths are gone. The `v2` there never named the wire
//! format, which the version byte does.
//!
//! Spec: [The sealed channel](https://calimero-network.github.io/core/protocol/networking/#the-sealed-channel),
//! [Encryption in transit](https://calimero-network.github.io/core/protocol/encryption/#in-transit).
//! Crate guide: [`crates/sealed/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/sealed/AGENTS.md).

pub mod client;
mod cookie;
pub mod file;
pub mod identity;
pub mod server;
mod session;
pub mod wrap;

pub use cookie::HANDSHAKE_COOKIE_HEADER;
pub use identity::{PeerKey, PeerProofKey, StaticKey, IDENTIFIED_VERSION, PEER_PROOF_HEADER};
pub use server::{
    derive_shared, expire_sessions, intercept, LowOrder, SealedOptions, SealedSession,
    SealedTransport, HANDSHAKE_PATH, RESEND_OF_HEADER, SEALED_PATH,
};
