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
//!             peer proves its own transport key (peers only; clients stay on NK)
//! hybrid      0x04 (NK) and 0x05 (IK): the same patterns under prologue
//!             "calimero/sealed-http/v2+mlkem1024", message 1 carrying an ML-KEM-1024
//!             encapsulation key, message 2 the ciphertext after the lifetime; the
//!             ML-KEM secret is mixed into the session keys (`hybrid`)
//! exchange    POST /sealed
//!   header    0x02 || session_id(16) || request_id (u64 BE; from 1, each used once)
//!   request   header || AES-256-GCM(req key, nonce = request_id || 0u32, aad = header, inner)
//!   response  frames: u32 BE length || AES-256-GCM(resp key, nonce = request_id || index, aad = header, kind || data)
//!   inner     u32 BE head length || head (JSON) || body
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
pub mod file;
pub mod hybrid;
pub mod identity;
pub mod server;
mod session;
pub mod wrap;

pub use client::PostQuantum;
pub use hybrid::{HYBRID_IDENTIFIED_VERSION, HYBRID_VERSION};
pub use identity::{PeerKey, StaticKey, IDENTIFIED_VERSION};
pub use server::{
    derive_shared, expire_sessions, intercept, LowOrder, SealedOptions, SealedSession,
    SealedTransport, HANDSHAKE_PATH, SEALED_PATH,
};
