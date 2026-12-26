//! Sealed transport: requests encrypted end to end to this node's attested key.
//!
//! The HTTP server speaks plain HTTP, and whatever TLS sits in front of it ends
//! outside the TD — at a reverse proxy, a load balancer, a relay — wherever the
//! operator points it. Everything that crosses that hop (bearer tokens, call
//! arguments, results) is readable there, attestation or not: a genuine quote
//! says what runs inside the TD and nothing about who reads the bytes on the way
//! in.
//!
//! Sealing closes that without trusting the transport:
//!
//! * At startup the server makes an X25519 **transport key**. It lives only in
//!   this process's memory — inside the TD on a TEE node — and is never written
//!   anywhere, so a restart replaces it.
//! * The node's `GET /attestation` returns its public half and commits to it in
//!   the quote's report data
//!   (`calimero_tee_attestation::attest_transport_binding`). A client that
//!   verifies the quote knows the key belongs to the attested TD.
//! * The client opens a **session** with a Noise NK handshake to that key
//!   ([`HANDSHAKE_PATH`]). The transport key only authenticates the node: the
//!   session keys come from both sides' ephemeral keys, which are discarded once
//!   the handshake ends. That is the forward secrecy — when a session is gone
//!   (after [`SESSION_LIFETIME`] at most), nothing can open what was sent in it,
//!   not even the transport key.
//! * The client wraps a whole HTTP request — method, path, headers (the bearer
//!   token among them) and body — seals it under the session and posts it to
//!   [`SEALED_PATH`]. [`intercept`] opens it, dispatches the inner request
//!   through the same router every other request takes (so auth, limits and
//!   metrics apply unchanged), and streams the response back in sealed frames.
//!
//! A proxy sees opaque POSTs. It cannot read a request or a response, cannot
//! forge a response frame the client accepts, cannot reorder, drop or truncate
//! frames unnoticed, and cannot replay a request: each carries an id its session
//! accepts once.
//!
//! Responses are framed rather than buffered, so a server-sent event stream is
//! sealed like any other response, frame by frame, until its session expires.
//! A WebSocket upgrade cannot cross a POST and is refused inside the envelope.
//!
//! Wire format (v2), which mero-js implements identically:
//!
//! ```text
//! handshake   Noise_NK_25519_AESGCM_SHA256, prologue "calimero/sealed-http/v2",
//!             the node's static key = the transport key
//!   request   POST /sealed/handshake
//!             0x02 || transport_pk || Noise message 1 (e, es; empty payload)
//!   response  0x02 || Noise message 2 (e, ee; payload = session_id(16) || lifetime secs, u32 BE)
//!   keys      (req key, resp key) = Split()
//!   busy      503 under load, with header x-calimero-handshake-cookie (see `cookie`):
//!             send the same request again once with that header
//! identified  version 0x03: Noise_IK_25519_AESGCM_SHA256, same prologue, a node
//!             calling a peer with its own transport key as its static key
//!   request   0x03 || transport_pk || Noise message 1 (e, es, s, ss; empty payload)
//!   response  0x03 || Noise message 2 (e, ee, se; payload as above)
//!             every request of the session carries the caller's key (`PeerKey`)
//!
//! renewal     inside a live session, an ordinary request: inner POST /sealed/renew,
//!             body = the handshake request body, answered inside the session with
//!             the handshake reply (once per session, in its last minutes)
//!
//! exchange    POST /sealed
//!   header    0x02 || session_id(16) || request_id (u64 BE; from 1, each used once)
//!   request   header || AES-256-GCM(req key, nonce = request_id || 0u32, aad = header, inner)
//!   response  frames, each u32 BE length || AES-256-GCM(resp key,
//!             nonce = request_id || frame index (u32 BE, from 0), aad = header, kind || data)
//!             kind 0 = head (JSON, first frame only), 1 = body bytes, 2 = end (empty)
//!             a response that stops without an end frame was cut short
//!   inner     u32 BE head length || head (JSON) || body
//!   req head  {"method": "POST", "path": "/apps/{app}/views?x=y", "headers": [[name, value], ..]}
//!   resp head {"status": 200, "headers": [[name, value], ..]}
//! ```
//!
//! Releases up to 1.0.0-rc.24 served the two endpoints at `/sealed/v2/handshake`
//! and `/sealed/v2`; 1.0.0-rc.25 to 1.0.0-rc.29 served those too, deprecated, and
//! this release no longer does. The `v2` there never named the wire format: the
//! version byte does, and it is still `0x02`.

use core::ops::Range;
use core::time::Duration;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Instant;

use axum::body::{to_bytes, Body, BodyDataStream, Bytes};
use axum::extract::{Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, EXPECT, HOST, RETRY_AFTER,
    TRANSFER_ENCODING, UPGRADE,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use curve25519_dalek::montgomery::MontgomeryPoint;
use futures_util::{stream, StreamExt};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rand::Rng;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::hkdf;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zeroize::{Zeroize, Zeroizing};

use crate::cookie::{CookieKey, COOKIE_WINDOW_SECS, HANDSHAKE_COOKIE_HEADER};
use crate::identity::{
    unix_secs, PeerKey, PeerProofKey, StaticKey, IDENTIFIED_VERSION, PEER_PROOF_HEADER,
};
pub use crate::session::SESSION_LIFETIME;
use crate::session::{
    is_zero, SessionId, SessionKeys, Sessions, IDENTIFIED_MESSAGE_1_LEN, MESSAGE_1_LEN,
    SESSION_ID_LEN,
};

/// Where a session is opened, under the node's mount (see [`SealedOptions`]).
pub const HANDSHAKE_PATH: &str = "/sealed/handshake";
/// Where sealed requests are posted, under the node's mount.
pub const SEALED_PATH: &str = "/sealed";
/// Content type of every sealed body.
pub const SEALED_CONTENT_TYPE: &str = "application/vnd.calimero.sealed";
/// The inner route a session renews itself at: a request sealed in it, whose
/// body is a handshake request, answered inside it with the handshake reply.
pub const RENEW_PATH: &str = "/sealed/renew";

/// The inner header a client puts on a request it sends again in a new
/// session after the node answered `unknown_session`, which travels in the
/// clear and so may be a relay's forgery sent after the node ran the request:
/// `{hex original session id}.{original request id}.{hex proof}`, the proof
/// the AES-256-GCM tag of nothing under the original session's request key,
/// nonce `request_id || 0xFFFFFFFF` (an index no request uses) and AAD
/// `RESEND_LABEL || original session id`. The node runs the resend only if
/// the original cannot have run and never will
/// (`Sessions::claim_resent`), else refuses it
/// `409 resent_request_may_have_run`. The node strips it: no route sees it.
pub const RESEND_OF_HEADER: &str = "x-calimero-sealed-resend-of";
pub(crate) const RESEND_LABEL: &[u8] = b"calimero.sealed.resend.v1\0";
/// The frame index a resend proof's nonce carries: no request or frame uses it.
pub(crate) const RESEND_INDEX: u32 = u32::MAX;

/// The sealed session a request was opened in, set by [`intercept`] on every
/// request it opens (last, so nothing upstream chooses it) and on no plain
/// request. It names the client's session, not the client: anyone may open
/// another, at the rate the handshake limit allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SealedSession(pub [u8; 16]);

const VERSION: u8 = 2;
/// `version || transport_pk || Noise message 1`.
const HANDSHAKE_LEN: usize = 1 + 32 + MESSAGE_1_LEN;
/// The same for an identified session (Noise IK, version 3).
const IDENTIFIED_HANDSHAKE_LEN: usize = 1 + 32 + IDENTIFIED_MESSAGE_1_LEN;
/// `version || session_id || request_id`, a request's AAD and its frames'.
const HEADER_LEN: usize = 1 + SESSION_ID_LEN + 8;
const TAG_LEN: usize = 16;

/// Largest sealed request accepted.
pub const MAX_SEALED_BYTES: usize = 64 * 1024 * 1024;
const _: () = assert!(
    MAX_SEALED_BYTES == 64 << 20,
    "the too_large refusal names 64 MiB"
);
/// Most of a refused request's body read and dropped before the refusal is sent,
/// so a client that sends its whole body before it reads gets the answer, not a
/// reset. Past it, or [`SEALED_READ_TIME`], the connection is closed instead.
const MAX_DISCARDED_BYTES: usize = 16 * MAX_SEALED_BYTES;
/// Sealed bytes held at once for sessions that proved their caller a peer, and as many again
/// for all others.
const MAX_SEALED_IN_FLIGHT: usize = 3 * MAX_SEALED_BYTES;
const LARGE_SEALED_BYTES: usize = 8 * 1024 * 1024; // a request past this is large
const KEPT_FROM_LARGE: usize = 32 * 1024 * 1024; // of the peers' bytes, for requests not large
pub const SEALED_READ_TIME: Duration = Duration::from_secs(120); // a 64 MiB body at 4.5 Mbit/s
const HANDSHAKE_READ_TIME: Duration = Duration::from_secs(10); // about a hundred bytes
const MAX_GROWTH: usize = 4 * 1024 * 1024; // unused capacity a request's buffer is charged for
/// Most data sealed into one frame, a head or a piece of body, so a client can
/// refuse a larger frame before holding any of it.
const MAX_FRAME_DATA: usize = 64 * 1024;
const MAX_HEAD_LEN: usize = MAX_FRAME_DATA; // an inner request's head, as large as a response's

/// Handshakes answered per second, node-wide, once the burst is spent. A
/// handshake needs no credential, so this is what bounds the work a stranger can
/// make the node do and how fast they can churn the session table. It is
/// node-wide because the node cannot tell clients apart: behind a proxy every
/// connection comes from the proxy. Per-client limits belong where client
/// addresses are known. It covers anonymous (NK) handshakes only.
pub const HANDSHAKES_PER_SECOND: f64 = 100.0;
pub const HANDSHAKE_BURST: f64 = 200.0;
/// The same for identified (IK) handshakes that prove their caller a peer
/// ([`PEER_PROOF_HEADER`]), in a bucket of their own: a flood of anonymous
/// handshakes, or of identified ones from strangers, never keeps a peer from
/// opening its session. An identified handshake without a valid proof draws on
/// the anonymous bucket: its version byte is anybody's to send.
const IDENTIFIED_HANDSHAKES_PER_SECOND: f64 = 50.0;
const IDENTIFIED_HANDSHAKE_BURST: f64 = 100.0;
/// Below this share of its burst the anonymous bucket is under load: a handshake
/// with no cookie is answered with one before any work is done. Half leaves a
/// sign-in rush of that size no extra round trip.
const COOKIE_LOAD_SHARE: f64 = 0.5;
/// The share of the anonymous handshake rate (burst likewise) that in-session
/// renewals are answered at, node-wide, in a bucket of their own: each is one
/// Diffie-Hellman, at most once per live session, and none draws on the
/// anonymous bucket, so a handshake flood does not stop sessions renewing.
const RENEWAL_SHARE: f64 = 0.5;
/// Peer proofs, and cookies, remembered at once (each set apart), each until it
/// is too old to verify: a proof relayed again is charged as anonymous, a cookie
/// sent again is answered with a fresh one. Only valid ones are remembered; past
/// this many, a new one counts as none rather than displace one.
const MAX_SEEN_MACS: usize = 1 << 14;
/// How often expired sessions are swept, which bounds how long their keys
/// outlive them.
const EXPIRY_SWEEP: Duration = Duration::from_secs(30);

const FRAME_HEAD: u8 = 0;
const FRAME_DATA: u8 = 1;
const FRAME_END: u8 = 2;

/// Tells nginx-style proxies not to buffer a response, which would hold back
/// every frame of a sealed event stream.
const X_ACCEL_BUFFERING: HeaderName = HeaderName::from_static("x-accel-buffering");

/// Headers that describe the hop, not the message, and so never cross the
/// envelope in either direction.
const HOP_HEADERS: [HeaderName; 5] = [CONNECTION, CONTENT_LENGTH, HOST, TRANSFER_ENCODING, UPGRADE];

/// How this node serves the sealed transport.
#[derive(Debug, Clone, Default)]
pub struct SealedOptions {
    /// Refuse unsealed requests, except for `unsealed_paths`.
    pub required: bool,
    /// Exact paths still served in the clear when sealing is required: what a
    /// client needs before it can seal (the attestation) and health probes.
    pub unsealed_paths: Vec<String>,
    /// Anonymous handshakes answered per second, node-wide, once the burst is
    /// spent (`None`: [`HANDSHAKES_PER_SECOND`]); the burst is twice the rate
    /// (`None`: [`HANDSHAKE_BURST`]). A cluster expecting many people to arrive
    /// at once (a sign-in rush) raises it.
    pub handshakes_per_second: Option<u32>,
    /// The key an identified handshake proves its caller a node of this
    /// cluster with ([`PEER_PROOF_HEADER`]); `None` (a node with no cluster
    /// key yet, a job node): every handshake is charged as anonymous.
    pub peer_proof: Option<PeerProofKey>,
}

/// The peer's X25519 public key is a low-order point: every secret with it is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LowOrder;

impl core::fmt::Display for LowOrder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("the peer key is a low-order point")
    }
}

impl std::error::Error for LowOrder {}

/// Keeps a derived key apart from every Noise step that uses the same key and HKDF.
const DERIVE_LABEL: &[u8] = b"calimero.sealed.derive.v1\0";

/// HKDF-SHA256 of an X25519 shared secret, `info` under `DERIVE_LABEL`; the
/// one derivation both ends of a wrap use. Refuses the all-zero secret of a
/// low-order point, in constant time.
pub fn derive_shared(
    shared: &[u8; 32],
    salt: &[u8],
    info: &[u8],
) -> Result<Zeroizing<[u8; 32]>, LowOrder> {
    if is_zero(shared) {
        return Err(LowOrder);
    }
    let mut key = Zeroizing::new([0u8; 32]);
    hkdf::Salt::new(hkdf::HKDF_SHA256, salt)
        .extract(shared.as_slice())
        .expand(&[DERIVE_LABEL, info], hkdf::HKDF_SHA256)
        // SAFETY: 32 bytes is far below HKDF-SHA256's output limit.
        .expect("a 32-byte HKDF output")
        .fill(key.as_mut_slice())
        .expect("the output is 32 bytes");
    Ok(key)
}

/// This process's transport key, and the sessions opened to it.
pub struct SealedTransport {
    secret: Zeroizing<[u8; 32]>,
    public: [u8; 32],
    sessions: Mutex<Sessions>,
    handshakes: Mutex<HandshakeLimit>,
    identified_handshakes: Mutex<HandshakeLimit>,
    renewals: Mutex<HandshakeLimit>,
    /// A test of a node that does not know [`RENEW_PATH`].
    #[cfg(test)]
    without_renewal: bool,
    peer_proof: Option<PeerProofKey>,
    /// Peer proofs already spent, each with the second it expires.
    seen_peer_proofs: Mutex<HashMap<[u8; 32], u64>>,
    cookie_key: CookieKey,
    /// Cookies already spent, each with the second it expires.
    seen_cookies: Mutex<HashMap<[u8; 32], u64>>,
    /// The most cookies a node admits in the span one is good for, and so most it remembers.
    seen_cookies_cap: usize,
    /// Bytes of [`MAX_SEALED_IN_FLIGHT`] not held by a client's request.
    clients_in_flight: Arc<Semaphore>,
    /// The same for the requests of proven peers.
    peers_in_flight: Arc<Semaphore>,
    /// Held to look at what is left and take from it in one step.
    taking: Mutex<()>,
    /// Where the envelope is served: the root, and the path prefix if any.
    mounts: Vec<String>,
    /// The unsealed paths still served when sealing is required; `None` when
    /// it is not.
    unsealed_allowed: Option<Vec<String>>,
    metrics: SealedMetrics,
}

impl core::fmt::Debug for SealedTransport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SealedTransport")
            .field("public", &hex::encode(self.public))
            .finish_non_exhaustive()
    }
}

impl SealedTransport {
    /// A new transport key.
    #[must_use]
    pub fn generate(options: &SealedOptions) -> Self {
        let mut secret = Zeroizing::new([0u8; 32]);
        UnwrapErr(SysRng).fill_bytes(secret.as_mut());
        Self::from_secret(secret, options, SealedMetrics::default())
    }

    fn from_secret(
        secret: Zeroizing<[u8; 32]>,
        options: &SealedOptions,
        metrics: SealedMetrics,
    ) -> Self {
        let public = MontgomeryPoint::mul_base_clamped(*secret).0;
        let unsealed_allowed = options.required.then(|| options.unsealed_paths.clone());
        Self {
            secret,
            public,
            sessions: Mutex::default(),
            handshakes: Mutex::new(HandshakeLimit::full(
                options
                    .handshakes_per_second
                    .map_or(HANDSHAKES_PER_SECOND, f64::from),
                options
                    .handshakes_per_second
                    .map_or(HANDSHAKE_BURST, |r| 2.0 * f64::from(r)),
                Instant::now(),
            )),
            identified_handshakes: Mutex::new(HandshakeLimit::full(
                IDENTIFIED_HANDSHAKES_PER_SECOND,
                IDENTIFIED_HANDSHAKE_BURST,
                Instant::now(),
            )),
            renewals: Mutex::new(HandshakeLimit::full(
                RENEWAL_SHARE
                    * options
                        .handshakes_per_second
                        .map_or(HANDSHAKES_PER_SECOND, f64::from),
                RENEWAL_SHARE
                    * options
                        .handshakes_per_second
                        .map_or(HANDSHAKE_BURST, |r| 2.0 * f64::from(r)),
                Instant::now(),
            )),
            #[cfg(test)]
            without_renewal: false,
            peer_proof: options.peer_proof.clone(),
            seen_peer_proofs: Mutex::default(),
            cookie_key: CookieKey::random(),
            seen_cookies: Mutex::default(),
            seen_cookies_cap: cookie_cap(options),
            clients_in_flight: Arc::new(Semaphore::new(MAX_SEALED_IN_FLIGHT)),
            peers_in_flight: Arc::new(Semaphore::new(MAX_SEALED_IN_FLIGHT)),
            taking: Mutex::default(),
            mounts: vec![String::new()],
            unsealed_allowed,
            metrics,
        }
    }

    #[must_use]
    pub const fn metrics(&self) -> &SealedMetrics {
        &self.metrics
    }

    #[must_use]
    pub const fn public_key(&self) -> [u8; 32] {
        self.public
    }

    /// A 32-byte key from X25519 between this transport key and `peer`, run
    /// through [`derive_shared`]. Never returns the raw shared secret.
    pub fn derive(
        &self,
        peer: &[u8; 32],
        salt: &[u8],
        info: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, LowOrder> {
        let shared = Zeroizing::new(MontgomeryPoint(*peer).mul_clamped(*self.secret).0);
        derive_shared(&shared, salt, info)
    }

    /// This transport key as the static key this process identifies itself
    /// with when it calls a peer ([`crate::client::SealedTransport::identified_as`]).
    #[must_use]
    pub fn static_key(&self) -> StaticKey {
        StaticKey::from_secret(&self.secret)
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record_session_count(&self, sessions: &Sessions) {
        self.metrics
            .sessions
            .store(sessions.len() as u64, Ordering::Relaxed);
    }

    /// Which envelope endpoint `path` names, for a caller outside this crate that times or
    /// counts envelopes apart from plain requests (the node's metrics): `"handshake"`,
    /// `"exchange"`, or `None` for a plain request.
    #[must_use]
    pub fn envelope(&self, path: &str) -> Option<&'static str> {
        self.route(path).map(|(endpoint, _)| match endpoint {
            Endpoint::Handshake => "handshake",
            Endpoint::Exchange => "exchange",
        })
    }

    /// Which envelope endpoint `path` names, and the mount it names it under.
    fn route(&self, path: &str) -> Option<(Endpoint, &str)> {
        self.mounts.iter().find_map(|mount| {
            let endpoint = match path.strip_prefix(mount.as_str())? {
                HANDSHAKE_PATH => Endpoint::Handshake,
                SEALED_PATH => Endpoint::Exchange,
                _ => return None,
            };
            Some((endpoint, mount.as_str()))
        })
    }

    fn refuses_unsealed(&self, path: &str) -> bool {
        self.unsealed_allowed
            .as_ref()
            .is_some_and(|allowed| !allowed.iter().any(|allowed| allowed == path))
    }

    /// Grow `sealed` to take `more` bytes, counting what it allocates into `held`,
    /// or refuse once the budget `held` is of has no room. Of the peers' budget a large
    /// request, by its `declared` length or what has come of it, leaves [`KEPT_FROM_LARGE`].
    fn reserve(
        &self,
        declared: Option<usize>,
        held: &mut OwnedSemaphorePermit,
        sealed: &mut Vec<u8>,
        more: usize,
    ) -> Result<(), Refusal> {
        let needed = sealed.len() + more;
        if needed <= sealed.capacity() {
            return Ok(());
        }
        // Callers refuse a body past MAX_SEALED_BYTES first, so this covers `needed`.
        let capacity = needed
            .max(2 * sealed.capacity())
            .min(needed + MAX_GROWTH)
            .min(MAX_SEALED_BYTES);
        let of_peers = Arc::ptr_eq(held.semaphore(), &self.peers_in_flight);
        let large = needed.max(declared.unwrap_or(0)) > LARGE_SEALED_BYTES;
        let kept = if of_peers && large {
            KEPT_FROM_LARGE
        } else {
            0
        };
        let grown = capacity - sealed.capacity();
        let taking = self.taking.lock().unwrap_or_else(PoisonError::into_inner);
        let permit = u32::try_from(grown)
            .ok()
            .filter(|_| held.semaphore().available_permits() >= grown + kept)
            .and_then(|len| {
                Arc::clone(held.semaphore())
                    .try_acquire_many_owned(len)
                    .ok()
            })
            .ok_or(Refusal {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "busy",
                message: "the node is holding too many sealed requests; retry shortly",
            })?;
        drop(taking);
        held.merge(permit);
        sealed.reserve_exact(capacity - sealed.len());
        Ok(())
    }

    /// Whether `proof` proves the identified handshake `body` a peer's, under
    /// this cluster's key, and has not been spent before.
    fn proves_peer(&self, proof: Option<&str>, body: &[u8]) -> bool {
        let (Some(key), Some(proof)) = (&self.peer_proof, proof) else {
            return false;
        };
        let now = unix_secs();
        let Some((mac, expires)) = key.verify(proof, body, now) else {
            return false;
        };
        spend(&self.seen_peer_proofs, mac, expires, now, MAX_SEEN_MACS)
    }

    /// Charges an anonymous handshake to the anonymous bucket. Under load it
    /// first wants the cookie it asked this `body` for: without one it is
    /// answered with a cookie, charged nothing, and no work is done.
    fn admit_anonymous(&self, cookie: Option<&str>, body: &[u8]) -> Result<(), Admission> {
        self.admit_anonymous_at(cookie, body, unix_secs(), Instant::now())
    }

    fn admit_anonymous_at(
        &self,
        cookie: Option<&str>,
        body: &[u8],
        now_secs: u64,
        now: Instant,
    ) -> Result<(), Admission> {
        let valid = cookie.and_then(|cookie| self.cookie_key.verify(cookie, body, now_secs));
        let mut limit = self
            .handshakes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !limit.under_load(now) {
            return if limit.admit(now) {
                Ok(())
            } else {
                Err(Admission::Busy)
            };
        }
        // Remembered before the token is taken, so a full set refuses the
        // cookie (a fresh one is asked for) instead of admitting it unremembered;
        // forgotten again if the bucket is empty, so only admitted cookies stay.
        let Some((mac, expires)) = valid else {
            return Err(Admission::Cookie);
        };
        let cap = self.seen_cookies_cap;
        if !spend(&self.seen_cookies, mac, expires, now_secs, cap) {
            return Err(Admission::Cookie);
        }
        if limit.admit(now) {
            return Ok(());
        }
        let _forgotten = self
            .seen_cookies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&mac);
        Err(Admission::Busy)
    }

    fn serves_renewal(&self) -> bool {
        #[cfg(test)]
        return !self.without_renewal;
        #[cfg(not(test))]
        true
    }

    fn refuse(&self, refusal: &Refusal) {
        debug!(code = refusal.code, "refused a sealed request");
        let _previous = self.metrics.refusals.fetch_add(1, Ordering::Relaxed);
    }
}

/// Handshakes the anonymous bucket admits in the span a cookie is remembered.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn cookie_cap(options: &SealedOptions) -> usize {
    let rate = options
        .handshakes_per_second
        .map_or(HANDSHAKES_PER_SECOND, f64::from);
    let span = (2 * COOKIE_WINDOW_SECS) as f64;
    let burst = options
        .handshakes_per_second
        .map_or(HANDSHAKE_BURST, |r| 2.0 * f64::from(r));
    (rate.mul_add(span, burst) as usize).max(1) + 1
}

/// Why an anonymous handshake was not admitted.
enum Admission {
    /// The bucket is empty.
    Busy,
    /// The node is under load: ask for a cookie with the same handshake again.
    Cookie,
}

/// Remembers the MAC until `expires` in `seen`, and whether it was new. Past
/// `cap` entries a new one is not remembered and counts as not new, rather
/// than displace one.
fn spend(
    seen: &Mutex<HashMap<[u8; 32], u64>>,
    mac: [u8; 32],
    expires: u64,
    now: u64,
    cap: usize,
) -> bool {
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() >= cap {
        seen.retain(|_, expires| *expires >= now);
    }
    if seen.len() >= cap {
        return false;
    }
    seen.insert(mac, expires).is_none()
}

#[derive(Clone, Copy)]
enum Endpoint {
    Handshake,
    Exchange,
}

/// A token bucket over handshakes.
struct HandshakeLimit {
    per_second: f64,
    burst: f64,
    tokens: f64,
    refilled: Instant,
}

impl HandshakeLimit {
    const fn full(per_second: f64, burst: f64, now: Instant) -> Self {
        Self {
            per_second,
            burst,
            tokens: burst,
            refilled: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.refilled).as_secs_f64();
        self.tokens = elapsed
            .mul_add(self.per_second, self.tokens)
            .min(self.burst);
        self.refilled = now;
    }

    fn under_load(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.tokens < self.burst * COOKIE_LOAD_SHARE
    }

    fn admit(&mut self, now: Instant) -> bool {
        self.refill(now);
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

/// Counters for this transport.
#[derive(Debug, Default)]
pub struct SealedMetrics {
    pub handshakes: AtomicU64,
    /// Sessions renewed inside themselves.
    pub renewals: AtomicU64,
    pub requests: AtomicU64,
    pub refusals: AtomicU64,
    /// Handshakes answered with a cookie to send again, not counted as refusals.
    pub cookie_replies: AtomicU64,
    /// Identified handshakes answered without a valid peer proof, where the node checks one.
    pub unproven: AtomicU64,
    pub sessions: AtomicU64,
}

/// Sweep expired sessions every `EXPIRY_SWEEP` until `shutdown`, so a
/// session's keys are dropped when it expires, not whenever it is next named.
/// Holds the transport weakly: it ends when the server does.
pub async fn expire_sessions(transport: Weak<SealedTransport>, shutdown: CancellationToken) {
    let mut ticker = tokio::time::interval(EXPIRY_SWEEP);
    let mut told = 0;
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = ticker.tick() => {}
        }
        let Some(transport) = transport.upgrade() else {
            return;
        };
        let unproven = transport.metrics.unproven.load(Ordering::Relaxed);
        if unproven > told {
            warn!(
                count = unproven - told,
                "sessions opened by callers that name a key without a valid peer proof; \
                 if they are nodes of this cluster, compare the clocks"
            );
            told = unproven;
        }
        let mut sessions = transport.sessions();
        sessions.expire(Instant::now());
        transport.record_session_count(&sessions);
    }
}

/// Route [`HANDSHAKE_PATH`] and [`SEALED_PATH`] through the envelope; pass
/// everything else by, unless sealing is required.
///
/// This has to wrap the router from outside, not sit on a route: the inner
/// request is handed back to the router to be routed afresh, and does not pass
/// through here again.
pub async fn intercept(
    State(transport): State<Arc<SealedTransport>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let Some((endpoint, mount)) = transport.route(path) else {
        if transport.refuses_unsealed(path) {
            let refusal = Refusal {
                status: StatusCode::FORBIDDEN,
                code: "sealed_required",
                message: "this node serves only sealed requests; attest, open a sealed \
                          session and send the request through it",
            };
            transport.refuse(&refusal);
            return refusal.into_response();
        }
        return next.run(request).await;
    };
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let mount = mount.to_owned();
    let result = match endpoint {
        Endpoint::Handshake => handshake(&transport, request).await,
        Endpoint::Exchange => open_and_dispatch(&transport, request, &mount, next).await,
    };
    result.unwrap_or_else(|refusal| {
        transport.refuse(&refusal);
        refusal.into_response()
    })
}

fn text_header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

async fn handshake(transport: &SealedTransport, request: Request) -> Result<Response, Refusal> {
    // At most a handshake's length is read before the limit, and only a MAC
    // or two checked: an identified handshake that proves its caller a peer
    // draws on the peers' bucket, and every other one on the anonymous bucket,
    // behind a cookie while the node is under load.
    let proof = text_header(request.headers(), PEER_PROOF_HEADER);
    let cookie = text_header(request.headers(), HANDSHAKE_COOKIE_HEADER);
    let read = to_bytes(request.into_body(), IDENTIFIED_HANDSHAKE_LEN);
    let body = tokio::time::timeout(HANDSHAKE_READ_TIME, read)
        .await
        .map_err(|_| Refusal {
            status: StatusCode::REQUEST_TIMEOUT,
            code: "timeout",
            message: "the handshake did not arrive in time",
        })?
        .map_err(|_| malformed())?;
    let (&[version], _) = body.split_first_chunk::<1>().ok_or_else(malformed)?;
    let identified = version == IDENTIFIED_VERSION;
    let proven = identified && transport.proves_peer(proof.as_deref(), &body);
    let busy = Refusal {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "busy",
        message: "too many sealed sessions are being opened; retry shortly",
    };
    if proven {
        let admitted = transport
            .identified_handshakes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .admit(Instant::now());
        if !admitted {
            return Err(busy);
        }
    } else {
        match transport.admit_anonymous(cookie.as_deref(), &body) {
            Ok(()) => {}
            Err(Admission::Busy) => return Err(busy),
            Err(Admission::Cookie) => {
                let _previous = transport
                    .metrics
                    .cookie_replies
                    .fetch_add(1, Ordering::Relaxed);
                let cookie = transport.cookie_key.issue(unix_secs(), &body);
                let mut response = busy.into_response();
                if let Ok(value) = HeaderValue::from_str(&cookie) {
                    let _previous = response
                        .headers_mut()
                        .insert(HANDSHAKE_COOKIE_HEADER, value);
                }
                return Ok(response);
            }
        }
    }
    let sealed = answer_handshake(transport, &body, proven)?;
    if identified && !proven && transport.peer_proof.is_some() {
        let _previous = transport.metrics.unproven.fetch_add(1, Ordering::Relaxed);
    }
    let _previous = transport.metrics.handshakes.fetch_add(1, Ordering::Relaxed);
    Ok(sealed_response(Body::from(sealed)))
}

/// Whether `body` is an identified handshake request, and its Noise message 1,
/// once its version, length and transport key are right.
fn parse_handshake<'a>(
    transport: &SealedTransport,
    body: &'a [u8],
) -> Result<(bool, &'a [u8]), Refusal> {
    let (&[version], rest) = body.split_first_chunk::<1>().ok_or_else(malformed)?;
    let identified = version == IDENTIFIED_VERSION;
    if !identified {
        check_version(version)?;
    }
    let expected = if identified {
        IDENTIFIED_HANDSHAKE_LEN
    } else {
        HANDSHAKE_LEN
    };
    if body.len() != expected {
        return Err(malformed());
    }
    let (transport_public, message_1) = rest.split_first_chunk::<32>().ok_or_else(malformed)?;
    if *transport_public != transport.public {
        // A restart replaced the key. The client has to attest again: taking a
        // new key from this response would be taking it from whoever sent it.
        return Err(Refusal {
            status: StatusCode::CONFLICT,
            code: "stale_transport_key",
            message: "the handshake is addressed to a transport key this node no longer holds; \
                      attest again for the current one",
        });
    }
    Ok((identified, message_1))
}

/// Answer the handshake request `body`, whatever bucket it was charged to:
/// open the session it asks for and return the reply.
fn answer_handshake(
    transport: &SealedTransport,
    body: &[u8],
    proven: bool,
) -> Result<Vec<u8>, Refusal> {
    let (identified, message_1) = parse_handshake(transport, body)?;

    let mut session_id: SessionId = [0; SESSION_ID_LEN];
    UnwrapErr(SysRng).fill_bytes(&mut session_id);
    let lifetime = transport.sessions().lifetime();
    let (message_2, keys, peer) = if identified {
        let (message_2, keys, peer) = crate::session::respond_identified(
            &transport.secret,
            message_1,
            &session_id,
            lifetime,
        )?;
        (message_2, keys, Some(peer))
    } else {
        let (message_2, keys) =
            crate::session::respond(&transport.secret, message_1, &session_id, lifetime)?;
        (message_2, keys, None)
    };
    {
        let mut sessions = transport.sessions();
        sessions.insert(session_id, keys, peer, proven, Instant::now());
        transport.record_session_count(&sessions);
    }

    let mut sealed = Vec::with_capacity(1 + message_2.len());
    sealed.push(if identified {
        IDENTIFIED_VERSION
    } else {
        VERSION
    });
    sealed.extend_from_slice(&message_2);
    Ok(sealed)
}

async fn open_and_dispatch(
    transport: &SealedTransport,
    request: Request,
    mount: &str,
    next: Next,
) -> Result<Response, Refusal> {
    let (outer, body) = request.into_parts();
    // Held until the inner request has been answered: its body is this buffer.
    let (sealed, _held) = read_envelope(transport, &outer.headers, body).await?;
    let mut sealed = Zeroizing::new(sealed);

    let envelope = RequestEnvelope::parse(&sealed)?;
    let (keys, expires, peer) = live_session(transport, &envelope.session_id)?;
    let plaintext = open_request(&keys, &envelope, &mut sealed)?;
    transport
        .sessions()
        .admit(&envelope.session_id, envelope.request_id, Instant::now())?;
    let (mut head, body_start) = split_inner(&sealed[plaintext.clone()])?;
    let body = plaintext.start + body_start..plaintext.end;
    claim_resent(transport, &mut head)?;

    let frames = FrameSealer::new(&keys, envelope.header, envelope.request_id);
    if transport.serves_renewal() && head.method == "POST" && head.path == RENEW_PATH {
        let reply = renew(
            transport,
            &envelope.session_id,
            &sealed[plaintext.start + body_start..plaintext.end],
        );
        let response = match reply {
            Ok(reply) => Response::new(Body::from(reply)),
            Err(refusal) => {
                transport.refuse(&refusal);
                refusal.into_response()
            }
        };
        return Ok(seal_response(frames, response, expires));
    }
    if head
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(UPGRADE.as_str()))
    {
        let refused = plain_error(
            StatusCode::NOT_IMPLEMENTED,
            "websocket_unsupported",
            "a WebSocket cannot be sealed; subscribe over server-sent events instead",
        );
        return Ok(seal_response(frames, refused, expires));
    }

    let mut inner = inner_request(head, take_body(sealed, body), mount)?;
    // A sealed request that names the envelope again would only open another.
    if transport.route(inner.uri().path()).is_some() {
        return Err(malformed());
    }
    // Whatever the server's own layers put on the outer request (connection
    // info, above all) belongs to the inner one: it is the same request.
    *inner.extensions_mut() = outer.extensions;
    // Which node opened the session, when it identified itself; set last, so
    // nothing upstream can have chosen it.
    // Which session it came in, set last for the same reason: the node keys
    // per-client limits on it (anonymous passkey ceremonies).
    let _previous = inner
        .extensions_mut()
        .insert(SealedSession(envelope.session_id));
    match peer {
        Some(key) => {
            let _previous = inner.extensions_mut().insert(PeerKey(key));
        }
        None => {
            let _previous = inner.extensions_mut().remove::<PeerKey>();
        }
    }
    // The outer hop's Host, X-Forwarded-Host and Origin are set by whoever
    // relays the envelope, which is not who sealed it: copying them in would let
    // a relay choose what the node reads as the request's origin. The inner request keeps only what the client sealed.
    let _previous = transport.metrics.requests.fetch_add(1, Ordering::Relaxed);

    let response = next.run(inner).await;
    Ok(seal_response(frames, response, expires))
}

/// Renew `session`, which sent `body` as a handshake request from inside
/// itself: the reply is the handshake reply, to go back inside the same
/// session. The new session comes from that handshake alone, with fresh
/// ephemeral keys on both sides; nothing of `session` or its keys goes into it
/// and the node keeps no link between the two, only that `session` renewed.
fn renew(
    transport: &SealedTransport,
    session: &SessionId,
    body: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let now = Instant::now();
    // Everything a bad request fails on comes before anything is spent.
    let (identified, _) = parse_handshake(transport, body)?;
    if identified {
        return Err(malformed());
    }
    // Cheap, so a session not due costs no Diffie-Hellman; the low-order check
    // (one) comes in `respond`, after the claim and the charge.
    transport.sessions().renewable(session, now)?;
    {
        // One lock claims the session's renewal and charges the budget, so
        // concurrent renewals of one session spend one token between them.
        let mut sessions = transport.sessions();
        sessions.renew(session, now)?;
        let admitted = transport
            .renewals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .admit(now);
        if !admitted {
            sessions.unrenew(session);
            return Err(Refusal {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "busy",
                message: "too many sessions are renewing; open a new one",
            });
        }
    }
    // A handshake that does not open leaves the renewal claimed: one bad
    // handshake spends one token, and the session falls back to a new one.
    let reply = answer_handshake(transport, body, false);
    if reply.is_ok() {
        let _previous = transport.metrics.renewals.fetch_add(1, Ordering::Relaxed);
    }
    reply
}

/// If `head` resends a request ([`RESEND_OF_HEADER`]), claim the original so
/// the node runs it at most once, and take the header off.
fn claim_resent(transport: &SealedTransport, head: &mut RequestHead) -> Result<(), Refusal> {
    let mut named = head
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(RESEND_OF_HEADER));
    let Some((_, value)) = named.next() else {
        return Ok(());
    };
    if named.next().is_some() {
        return Err(malformed());
    }
    let mut parts = value.split('.');
    let (Some(original), Some(request_id), Some(proof), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(malformed());
    };
    let original: SessionId = hex::decode(original)
        .ok()
        .and_then(|id| id.try_into().ok())
        .ok_or_else(malformed)?;
    let request_id: u64 = request_id.parse().map_err(|_| malformed())?;
    let proof = hex::decode(proof).map_err(|_| malformed())?;
    transport
        .sessions()
        .claim_resent(&original, request_id, &proof, Instant::now())?;
    head.headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case(RESEND_OF_HEADER));
    Ok(())
}

/// Whether `proof` is the tag a resend of `original`'s `request_id` carries
/// under that session's request key ([`RESEND_OF_HEADER`]).
pub(crate) fn resend_proof_holds(
    keys: &SessionKeys,
    original: &SessionId,
    request_id: u64,
    proof: &[u8],
) -> bool {
    let mut tag = proof.to_vec();
    let aad = [RESEND_LABEL, original.as_slice()].concat();
    aead_key(&keys.request)
        .open_in_place(nonce(request_id, RESEND_INDEX), Aad::from(&aad), &mut tag)
        .is_ok_and(|plain| plain.is_empty())
}

fn live_session(
    transport: &SealedTransport,
    session_id: &SessionId,
) -> Result<(SessionKeys, Instant, Option<[u8; 32]>), Refusal> {
    let mut sessions = transport.sessions();
    let found = sessions.keys(session_id, Instant::now());
    transport.record_session_count(&sessions);
    found
}

/// A sealed request's bytes, counted against its caller's budget while the permit
/// lives. A header naming no open session is refused and the rest discarded.
async fn read_envelope(
    transport: &SealedTransport,
    headers: &HeaderMap,
    body: Body,
) -> Result<(Vec<u8>, OwnedSemaphorePermit), Refusal> {
    let too_large = || Refusal {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: "too_large",
        message: "a sealed request is limited to 64 MiB",
    };
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    let mut chunks = body.into_data_stream();
    // A body that stops arriving would otherwise hold its share of the budget forever.
    let deadline = tokio::time::Instant::now() + SEALED_READ_TIME;
    if declared.is_some_and(|len| len > MAX_SEALED_BYTES) {
        // A client waiting for `100 Continue` has sent nothing yet: reading would
        // only ask it for the body this refuses.
        let waiting = headers
            .get(EXPECT)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"100-continue"));
        if !waiting {
            discard(&mut chunks, 0, declared, deadline).await;
        }
        return Err(too_large());
    }

    let mut sealed = Vec::new();
    let mut start = Vec::with_capacity(HEADER_LEN + TAG_LEN); // checked before anything is charged
    let mut held = nothing_of(&transport.clients_in_flight);
    let mut seen = 0;
    loop {
        let chunk = match tokio::time::timeout_at(deadline, chunks.next()).await {
            Ok(Some(chunk)) => chunk.map_err(|_| malformed())?,
            Ok(None) => break,
            Err(_) => {
                return Err(Refusal {
                    status: StatusCode::REQUEST_TIMEOUT,
                    code: "timeout",
                    message: "the sealed request did not arrive in time",
                })
            }
        };
        seen += chunk.len();
        if seen > MAX_SEALED_BYTES {
            drop((sealed, held, chunk));
            discard(&mut chunks, seen, declared, deadline).await;
            return Err(too_large());
        }
        let admitted = admit_start(transport, &mut start, &chunk, &mut held).and_then(|taken| {
            // The first bytes join the buffer, and are charged, once their session is known.
            let first: &[u8] = if taken > 0 && start.len() == HEADER_LEN + TAG_LEN {
                &start
            } else {
                &[]
            };
            let rest = &chunk[taken..];
            transport
                .reserve(declared, &mut held, &mut sealed, first.len() + rest.len())
                .map(|()| {
                    sealed.extend_from_slice(first);
                    sealed.extend_from_slice(rest);
                })
        });
        if let Err(refusal) = admitted {
            drop((sealed, held, chunk));
            discard(&mut chunks, seen, declared, deadline).await;
            return Err(refusal);
        }
    }
    Ok((sealed, held))
}

/// Read the rest of a refused request's body without keeping any of it, so a
/// client mid-upload gets the refusal it acts on instead of a reset: a client
/// that sends its whole body before it reads, as many do, never sees an answer
/// sent early, since closing a connection with its body unread resets it and the
/// reset throws away what the client had yet to read. `seen` bytes are already
/// read; past [`MAX_DISCARDED_BYTES`] or `deadline` this gives up, and the
/// connection closes under the refusal.
async fn discard(
    chunks: &mut BodyDataStream,
    mut seen: usize,
    declared: Option<usize>,
    deadline: tokio::time::Instant,
) {
    if declared.is_some_and(|len| len > MAX_DISCARDED_BYTES) {
        return;
    }
    while seen <= MAX_DISCARDED_BYTES {
        let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(deadline, chunks.next()).await else {
            return;
        };
        seen += chunk.len();
    }
}

/// Take a request's first bytes and check the session they name before anything is
/// charged, so a full budget never hides an expired session. Makes `held` a permit of the
/// peers' budget if a proven peer opened that session. Returns the bytes taken.
fn admit_start(
    transport: &SealedTransport,
    start: &mut Vec<u8>,
    chunk: &[u8],
    held: &mut OwnedSemaphorePermit,
) -> Result<usize, Refusal> {
    let wanted = HEADER_LEN + TAG_LEN;
    if start.len() == wanted {
        return Ok(0);
    }
    let take = (wanted - start.len()).min(chunk.len());
    start.extend_from_slice(&chunk[..take]);
    if start.len() == wanted {
        let envelope = RequestEnvelope::parse(start)?;
        let _session = live_session(transport, &envelope.session_id)?;
        if transport.sessions().is_proven(&envelope.session_id) {
            *held = nothing_of(&transport.peers_in_flight);
        }
    }
    Ok(take)
}

/// A permit for no bytes of `budget`, to be grown by [`SealedTransport::reserve`].
fn nothing_of(budget: &Arc<Semaphore>) -> OwnedSemaphorePermit {
    Arc::clone(budget)
        .try_acquire_many_owned(0)
        // SAFETY: the budget is never closed, and taking nothing always succeeds.
        .expect("an empty permit")
}

fn check_version(version: u8) -> Result<(), Refusal> {
    if version == VERSION {
        Ok(())
    } else {
        Err(Refusal::bad_request(
            "unsupported_version",
            "unsupported sealed transport version",
        ))
    }
}

/// A refusal of the envelope itself. It goes back in the clear: the request
/// could not be opened, so there is nothing to seal it under.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) status: StatusCode,
    pub(crate) code: &'static str,
    pub(crate) message: &'static str,
}

impl Refusal {
    pub(crate) const fn bad_request(code: &'static str, message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code,
            message,
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(json!({ "status": self.status.as_u16(), "error": self.code, "message": self.message })),
        )
            .into_response();
        if self.status == StatusCode::SERVICE_UNAVAILABLE {
            let _previous = response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

pub(crate) const fn malformed() -> Refusal {
    Refusal::bad_request("malformed", "the sealed request is malformed")
}

struct RequestEnvelope {
    header: [u8; HEADER_LEN],
    session_id: SessionId,
    request_id: u64,
}

impl RequestEnvelope {
    fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        if bytes.len() < HEADER_LEN + TAG_LEN {
            return Err(malformed());
        }
        let (header, _) = bytes
            .split_first_chunk::<HEADER_LEN>()
            .ok_or_else(malformed)?;
        let (&[version], rest) = header.split_first_chunk::<1>().ok_or_else(malformed)?;
        check_version(version)?;
        let (session_id, request_id) = rest
            .split_first_chunk::<SESSION_ID_LEN>()
            .ok_or_else(malformed)?;
        let request_id = u64::from_be_bytes(request_id.try_into().map_err(|_| malformed())?);
        Ok(Self {
            header: *header,
            session_id: *session_id,
            request_id,
        })
    }
}

fn aead_key(key: &[u8; 32]) -> LessSafeKey {
    // SAFETY: AES-256-GCM takes exactly a 32-byte key.
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte AES-256-GCM key"))
}

/// `request_id || index`: unique per key, since a session admits each request
/// id once and numbers each response's frames from zero.
fn nonce(request_id: u64, index: u32) -> Nonce {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[..8].copy_from_slice(&request_id.to_be_bytes());
    nonce[8..].copy_from_slice(&index.to_be_bytes());
    Nonce::assume_unique_for_key(nonce)
}

/// Open the request `sealed` carries in place, returning where its plaintext lies.
fn open_request(
    keys: &SessionKeys,
    envelope: &RequestEnvelope,
    sealed: &mut [u8],
) -> Result<Range<usize>, Refusal> {
    let ciphertext = sealed.get_mut(HEADER_LEN..).ok_or_else(malformed)?;
    let len = aead_key(&keys.request)
        .open_in_place(
            nonce(envelope.request_id, 0),
            Aad::from(&envelope.header),
            ciphertext,
        )
        .map_err(|_| {
            Refusal::bad_request(
                "undecryptable",
                "the sealed request did not open under its session",
            )
        })?
        .len();
    Ok(HEADER_LEN..HEADER_LEN + len)
}

/// The inner body, handed on in the opened envelope's own buffer rather than a
/// copy. Everything before it, the head and its credentials, is wiped first.
fn take_body(mut sealed: Zeroizing<Vec<u8>>, body: Range<usize>) -> Bytes {
    let mut buffer = core::mem::take(&mut *sealed);
    buffer[..body.start].zeroize();
    buffer.truncate(body.end);
    Bytes::from(buffer).slice(body.start..)
}

/// Seals one response's frames, numbering them.
struct FrameSealer {
    key: LessSafeKey,
    aad: [u8; HEADER_LEN],
    request_id: u64,
    index: u32,
}

impl FrameSealer {
    fn new(keys: &SessionKeys, aad: [u8; HEADER_LEN], request_id: u64) -> Self {
        Self {
            key: aead_key(&keys.response),
            aad,
            request_id,
            index: 0,
        }
    }

    /// `None` once the frame index is spent — some four billion frames, far
    /// past any session's lifetime.
    fn seal(&mut self, kind: u8, data: &[u8]) -> Option<Bytes> {
        let index = self.index;
        self.index = index.checked_add(1)?;
        let mut frame = Vec::with_capacity(4 + 1 + data.len() + TAG_LEN);
        let len = u32::try_from(1 + data.len() + TAG_LEN).ok()?;
        frame.extend_from_slice(&len.to_be_bytes());
        frame.push(kind);
        frame.extend_from_slice(data);
        let tag = self
            .key
            .seal_in_place_separate_tag(
                nonce(self.request_id, index),
                Aad::from(&self.aad),
                &mut frame[4..],
            )
            .ok()?;
        frame.extend_from_slice(tag.as_ref());
        Some(Bytes::from(frame))
    }
}

/// Stream `response` back as sealed frames: its head, its body as it is
/// produced, then an end frame. At `expires` the session's keys are due to be
/// gone, so a response still streaming then is cut off without an end frame,
/// and its client reconnects under a new session.
fn seal_response(mut frames: FrameSealer, response: Response, expires: Instant) -> Response {
    let (parts, body) = response.into_parts();
    let head = ResponseHead {
        status: parts.status.as_u16(),
        headers: header_pairs(&parts.headers),
    };
    // SAFETY: a plain struct of an integer and strings always serializes.
    let mut head = serde_json::to_vec(&head).expect("response head serializes");
    let mut body = body;
    // Every frame fits in 64 KiB, so a client can refuse anything larger
    // without buffering it. Headers that do not fit are not sent at all.
    if head.len() > MAX_FRAME_DATA {
        let (parts, error) = plain_error(
            StatusCode::BAD_GATEWAY,
            "headers_too_large",
            "the response headers are too large to seal",
        )
        .into_parts();
        head = serde_json::to_vec(&ResponseHead {
            status: parts.status.as_u16(),
            headers: header_pairs(&parts.headers),
        })
        // SAFETY: as above.
        .expect("response head serializes");
        body = error;
    }
    let first = frames.seal(FRAME_HEAD, &head);

    let state = Streaming {
        frames,
        body: body.into_data_stream(),
        pending: Bytes::new(),
        deadline: tokio::time::Instant::from_std(expires),
        done: false,
    };
    let rest = stream::unfold(state, Streaming::next_frame);
    let frames = stream::iter(first)
        .chain(rest)
        .map(Ok::<_, core::convert::Infallible>);
    sealed_response(Body::from_stream(frames))
}

struct Streaming {
    frames: FrameSealer,
    body: BodyDataStream,
    /// Body bytes read but not yet sealed, when a chunk is larger than a frame.
    pending: Bytes,
    deadline: tokio::time::Instant,
    done: bool,
}

impl Streaming {
    async fn next_frame(mut self) -> Option<(Bytes, Self)> {
        if self.done {
            return None;
        }
        if self.pending.is_empty() {
            match tokio::time::timeout_at(self.deadline, self.body.next()).await {
                Ok(Some(Ok(chunk))) => self.pending = chunk,
                Ok(None) => {
                    self.done = true;
                    let end = self.frames.seal(FRAME_END, &[])?;
                    return Some((end, self));
                }
                // The inner response failed, or the session expired: stop
                // without an end frame, so the client knows it was cut short.
                Ok(Some(Err(_))) | Err(_) => return None,
            }
        }
        let piece = self
            .pending
            .split_to(self.pending.len().min(MAX_FRAME_DATA));
        let frame = self.frames.seal(FRAME_DATA, &piece)?;
        Some((frame, self))
    }
}

fn sealed_response(body: Body) -> Response {
    (
        [
            (CONTENT_TYPE, HeaderValue::from_static(SEALED_CONTENT_TYPE)),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (X_ACCEL_BUFFERING, HeaderValue::from_static("no")),
        ],
        body,
    )
        .into_response()
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequestHead {
    method: String,
    path: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResponseHead {
    status: u16,
    headers: Vec<(String, String)>,
}

/// The inner request's head, and where its body starts.
fn split_inner(plaintext: &[u8]) -> Result<(RequestHead, usize), Refusal> {
    let (len, rest) = plaintext.split_first_chunk::<4>().ok_or_else(malformed)?;
    let len = usize::try_from(u32::from_be_bytes(*len)).map_err(|_| malformed())?;
    if len > MAX_HEAD_LEN {
        return Err(malformed());
    }
    let head = rest.get(..len).ok_or_else(malformed)?;
    let head = serde_json::from_slice(head).map_err(|_| malformed())?;
    Ok((head, 4 + len))
}

/// The inner request, routed under `mount` — the prefix the envelope arrived
/// under — so it reaches the router exactly as a direct request through the
/// client's base URL would.
fn inner_request(head: RequestHead, body: Bytes, mount: &str) -> Result<Request, Refusal> {
    let method = Method::from_bytes(head.method.as_bytes()).map_err(|_| malformed())?;
    // Origin-form only: the router must see a path.
    if !head.path.starts_with('/') {
        return Err(malformed());
    }
    let uri: Uri = format!("{mount}{}", head.path)
        .parse()
        .map_err(|_| malformed())?;
    let body_len = body.len();
    let mut request = Request::new(Body::from(body));
    *request.method_mut() = method;
    *request.uri_mut() = uri;
    let headers = request.headers_mut();
    for (name, value) in head.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| malformed())?;
        if HOP_HEADERS.contains(&name) {
            continue;
        }
        let value = HeaderValue::from_str(&value).map_err(|_| malformed())?;
        let _previous = headers.append(name, value);
    }
    let _previous = headers.insert(CONTENT_LENGTH, HeaderValue::from(body_len));
    Ok(request)
}

fn plain_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "status": status.as_u16(), "error": code, "message": message })),
    )
        .into_response()
}

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| !HOP_HEADERS.contains(name))
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod renewal_tests;

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::body::{to_bytes, Body};
    use axum::extract::Request;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use futures_util::StreamExt;
    use zeroize::Zeroizing;

    use super::{
        handshake, read_envelope, unix_secs, Admission, PeerProofKey, Refusal, SealedOptions,
        SealedTransport, SessionKeys, CONTENT_LENGTH, KEPT_FROM_LARGE, LARGE_SEALED_BYTES,
        MAX_SEALED_BYTES, MAX_SEALED_IN_FLIGHT, SESSION_ID_LEN, VERSION,
    };

    /// A refusal in the clear is the node's common error shape, so one decoder reads it.
    #[tokio::test]
    async fn a_busy_refusal_is_the_common_error_shape() {
        let response = Refusal {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "busy",
            message: "retry shortly",
        }
        .into_response();
        assert_eq!(response.headers()["retry-after"], "1");
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "status": 503, "error": "busy", "message": "retry shortly" })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_handshake_that_stops_arriving_is_refused() {
        let transport = SealedTransport::generate(&SealedOptions::default());
        let start = futures_util::stream::iter([Ok::<_, core::convert::Infallible>("x")]);
        let body = futures_util::StreamExt::chain(start, futures_util::stream::pending());
        let refusal = tokio::time::timeout(
            Duration::from_secs(60),
            handshake(&transport, Request::new(Body::from_stream(body))),
        )
        .await
        .expect("refused before the caller gives up")
        .unwrap_err();
        assert_eq!(refusal.status, StatusCode::REQUEST_TIMEOUT);
    }

    const STRANGER: u8 = 1;
    const CLAIMS_TO_BE_A_PEER: u8 = 2;
    const PEER: u8 = 3;
    const HEARTBEAT: usize = 200;

    /// A node with a session of each kind of caller.
    fn node_with_sessions() -> Arc<SealedTransport> {
        let transport = Arc::new(SealedTransport::generate(&SealedOptions::default()));
        for (id, key, proven) in [
            (STRANGER, None, false),
            (CLAIMS_TO_BE_A_PEER, Some([9; 32]), false),
            (PEER, Some([8; 32]), true),
        ] {
            let keys = SessionKeys {
                request: Zeroizing::new([id; 32]),
                response: Zeroizing::new([id; 32]),
            };
            let id = [id; SESSION_ID_LEN];
            transport
                .sessions()
                .insert(id, keys, key, proven, Instant::now());
        }
        transport
    }

    /// The first `len` bytes of a request in session `id`.
    fn start_of(id: u8, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        bytes[0] = VERSION;
        bytes[1..=SESSION_ID_LEN].fill(id);
        bytes
    }

    /// Reads a whole request of `len` bytes in session `id`.
    async fn read(transport: &SealedTransport, id: u8, len: usize) -> Result<(), &'static str> {
        let body = Body::from(start_of(id, len));
        let read = read_envelope(transport, &HeaderMap::new(), body).await;
        read.map(|_| ()).map_err(|refusal| refusal.code)
    }

    /// `n` requests in session `id` that stop after `len` bytes.
    async fn unfinished(
        transport: &Arc<SealedTransport>,
        id: u8,
        n: usize,
        len: usize,
    ) -> tokio::task::JoinSet<()> {
        unfinished_declaring(transport, id, n, len, None).await
    }

    async fn unfinished_declaring(
        transport: &Arc<SealedTransport>,
        id: u8,
        n: usize,
        len: usize,
        declared: Option<usize>,
    ) -> tokio::task::JoinSet<()> {
        let mut held = tokio::task::JoinSet::new();
        for _ in 0..n {
            let transport = Arc::clone(transport);
            let _reading = held.spawn(async move {
                let start = Ok::<_, core::convert::Infallible>(start_of(id, len));
                let rest = futures_util::stream::pending();
                let body = Body::from_stream(futures_util::stream::iter([start]).chain(rest));
                let headers = declared.map(|len| (CONTENT_LENGTH, len.into()));
                let headers = headers.into_iter().collect();
                let _never = read_envelope(&transport, &headers, body).await;
            });
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        held
    }

    /// Unfinished requests of one kind of caller take that kind's budget only, and give it back
    /// when they are cancelled.
    #[tokio::test(start_paused = true)]
    async fn clients_and_peers_hold_sealed_bytes_apart() {
        let transport = node_with_sessions();
        for (filling, refused, served) in [
            (STRANGER, vec![STRANGER, CLAIMS_TO_BE_A_PEER], vec![PEER]),
            (PEER, vec![PEER], vec![STRANGER, CLAIMS_TO_BE_A_PEER]),
        ] {
            // Not large, so they may take all of it.
            let n = MAX_SEALED_IN_FLIGHT / LARGE_SEALED_BYTES;
            let mut held = unfinished(&transport, filling, n, LARGE_SEALED_BYTES).await;
            for len in [HEARTBEAT, 4 << 20] {
                for id in &refused {
                    let got = read(&transport, *id, len).await;
                    assert_eq!(got, Err("busy"), "{filling} fills, {id} asks");
                }
                for id in &served {
                    let got = read(&transport, *id, len).await;
                    assert_eq!(got, Ok(()), "{filling} fills, {id} asks");
                }
            }
            held.shutdown().await;
            for id in &refused {
                let got = read(&transport, *id, MAX_SEALED_BYTES).await;
                assert_eq!(got, Ok(()), "room again for {id}");
            }
        }
    }

    /// Large requests of peers, however many and whether they have come or are only declared,
    /// leave room for the small ones.
    #[tokio::test(start_paused = true)]
    async fn large_requests_of_peers_leave_room_for_small_ones() {
        const APPEND: usize = 6 << 20;
        for (len, declared) in [
            (16 << 20, None),
            (LARGE_SEALED_BYTES, Some(MAX_SEALED_BYTES)),
        ] {
            let transport = node_with_sessions();
            let _held = unfinished_declaring(&transport, PEER, 64, len, declared).await;
            let left = transport.peers_in_flight.available_permits();
            assert_eq!(left, KEPT_FROM_LARGE, "{len} bytes of {declared:?}");
            assert_eq!(read(&transport, PEER, 16 << 20).await, Err("busy"));
            let _appends = unfinished(&transport, PEER, 3, APPEND).await;
            assert_eq!(read(&transport, PEER, APPEND).await, Ok(()));
            assert_eq!(read(&transport, PEER, HEARTBEAT).await, Ok(()));
        }
    }

    /// A peer proof counts once, under this cluster's key, while it is fresh:
    /// one a relay saw and sends again, one under another cluster's key and
    /// one from the wrong time all leave the handshake anonymous.
    #[test]
    fn a_peer_proof_counts_once_under_its_cluster_key_while_fresh() {
        let key = PeerProofKey::new([9; 32]);
        let transport = SealedTransport::generate(&SealedOptions {
            peer_proof: Some(key.clone()),
            ..SealedOptions::default()
        });
        let body = b"an identified handshake";
        let now = unix_secs();
        let proof = key.prove(now, body);
        assert!(transport.proves_peer(Some(&proof), body));
        assert!(!transport.proves_peer(Some(&proof), body), "spent");
        assert!(!transport.proves_peer(Some(&key.prove(now, b"another")), body));
        let stranger = PeerProofKey::new([8; 32]);
        assert!(!transport.proves_peer(Some(&stranger.prove(now, body)), body));
        assert!(!transport.proves_peer(Some(&key.prove(now - 600, body)), body));
        assert!(!transport.proves_peer(None, body));

        let keyless = SealedTransport::generate(&SealedOptions::default());
        assert!(!keyless.proves_peer(Some(&key.prove(now, body)), body));
    }

    /// A node with 20 handshakes a second (burst 40, load at 20 tokens) holding
    /// `tokens` as of `now`, so a test that passes `now` on sees no refill.
    fn node_holding(tokens: f64, now: Instant) -> SealedTransport {
        let transport = SealedTransport::generate(&SealedOptions {
            handshakes_per_second: Some(20),
            ..SealedOptions::default()
        });
        let mut limit = transport.handshakes.lock().unwrap();
        limit.tokens = tokens;
        limit.refilled = now;
        drop(limit);
        transport
    }

    fn tokens(transport: &SealedTransport) -> f64 {
        transport.handshakes.lock().unwrap().tokens
    }

    /// Under load an uncookied handshake is answered with a cookie and costs
    /// nothing; at the threshold the node asks for none.
    #[test]
    fn under_load_a_handshake_is_asked_for_a_cookie_and_costs_nothing() {
        let now = Instant::now();
        let transport = node_holding(5.0, now);
        let asked = transport.admit_anonymous_at(None, b"body", 1_000, now);
        assert!(matches!(asked, Err(Admission::Cookie)));
        assert!((tokens(&transport) - 5.0).abs() < 1e-9);

        let transport = node_holding(20.0, now);
        assert!(transport
            .admit_anonymous_at(None, b"body", 1_000, now)
            .is_ok());
    }

    /// A cookie from a window gone by is answered with a fresh one, through
    /// the admission itself and not only the cookie's own check.
    #[test]
    fn an_expired_cookie_is_not_admitted_and_a_live_one_is() {
        let now = Instant::now();
        let transport = node_holding(5.0, now);
        let cookie = transport.cookie_key.issue(1_000, b"body");
        let late = transport.admit_anonymous_at(Some(&cookie), b"body", 1_025, now);
        assert!(matches!(late, Err(Admission::Cookie)));
        let in_time = transport.admit_anonymous_at(Some(&cookie), b"body", 1_010, now);
        assert!(in_time.is_ok());
    }

    /// With the seen set full of live cookies a new cookie is refused, not
    /// admitted unremembered, and costs no token; once the others have
    /// expired it is admitted.
    #[test]
    fn a_full_seen_set_refuses_a_new_cookie_until_one_expires() {
        let now = Instant::now();
        let mut transport = node_holding(5.0, now);
        transport.seen_cookies_cap = 1;
        let first = transport.cookie_key.issue(1_000, b"one");
        let second = transport.cookie_key.issue(1_000, b"two");
        assert!(transport
            .admit_anonymous_at(Some(&first), b"one", 1_000, now)
            .is_ok());
        let before = tokens(&transport);
        let refused = transport.admit_anonymous_at(Some(&second), b"two", 1_001, now);
        assert!(matches!(refused, Err(Admission::Cookie)));
        assert!((tokens(&transport) - before).abs() < 1e-9);
        let later = transport.cookie_key.issue(1_030, b"two");
        assert!(transport
            .admit_anonymous_at(Some(&later), b"two", 1_030, now)
            .is_ok());
    }

    /// A cookie refused `busy` for want of a token is not remembered.
    #[test]
    fn a_cookie_refused_busy_is_not_remembered() {
        let now = Instant::now();
        let transport = node_holding(0.5, now);
        let cookie = transport.cookie_key.issue(1_000, b"body");
        let refused = transport.admit_anonymous_at(Some(&cookie), b"body", 1_000, now);
        assert!(matches!(refused, Err(Admission::Busy)));
        assert!(transport.seen_cookies.lock().unwrap().is_empty());
        // Half a second on there is a token, and the same cookie is good.
        let later = now + Duration::from_millis(500);
        assert!(transport
            .admit_anonymous_at(Some(&cookie), b"body", 1_000, later)
            .is_ok());
    }

    /// A cookie answers its own handshake and no other, once; a forged one
    /// answers none.
    #[test]
    fn a_cookie_is_bound_to_its_handshake_spent_by_it_and_not_forged() {
        let now = Instant::now();
        let transport = node_holding(5.0, now);
        let cookie = transport.cookie_key.issue(1_000, b"one");
        let other = transport.admit_anonymous_at(Some(&cookie), b"two", 1_000, now);
        assert!(matches!(other, Err(Admission::Cookie)));
        assert!(transport
            .admit_anonymous_at(Some(&cookie), b"one", 1_000, now)
            .is_ok());
        let again = transport.admit_anonymous_at(Some(&cookie), b"one", 1_000, now);
        assert!(matches!(again, Err(Admission::Cookie)), "spent");
        let (_, mac) = cookie.split_once('.').unwrap();
        for forged in [format!("99.{mac}"), format!("x.{mac}"), "x".to_owned()] {
            let forged = transport.admit_anonymous_at(Some(&forged), b"one", 1_000, now);
            assert!(matches!(forged, Err(Admission::Cookie)));
        }
    }

    /// A cookie reply is counted as one, and not as a refusal.
    #[tokio::test]
    async fn a_cookie_reply_counts_apart_from_refusals() {
        let transport = node_holding(0.0, Instant::now());
        let body = [&[2u8][..], &transport.public_key(), &[0u8; 48]].concat();
        let request = Request::builder().body(Body::from(body)).unwrap();
        let response = handshake(&transport, request).await.unwrap();
        assert_eq!(response.status(), 503);
        assert!(response
            .headers()
            .contains_key("x-calimero-handshake-cookie"));
        let metrics = transport.metrics();
        assert_eq!(metrics.cookie_replies.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.refusals.load(Ordering::Relaxed), 0);
    }
}
