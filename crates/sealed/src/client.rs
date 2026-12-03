//! Requests sealed end to end to a TEE node's attested transport key.
//!
//! For a node whose TLS ends outside the TD — at a proxy, a load balancer, a
//! relay — where everything crossing that hop (bearer tokens, call
//! arguments, results) is readable. A [`SealedTransport`] opens a session with a
//! Noise NK handshake to the X25519 key the node's quote commits to, seals each
//! whole HTTP request under it, and opens the response frame by frame, so only
//! the attested TD reads either. The session keys come from both sides'
//! ephemeral keys: once a session is gone (an hour at most), what was sent in it
//! cannot be opened, not even with the transport key.
//!
//! The node's side, and the wire format this implements byte for byte (as
//! mero-js does), are in this crate's `server` module:
//!
//! ```text
//! handshake   Noise_NK_25519_AESGCM_SHA256, prologue "calimero/sealed-http/v2"
//!   request   POST /sealed/handshake   0x02 || transport_pk || Noise message 1
//!   response  0x02 || Noise message 2 (payload = session_id(16) || lifetime secs, u32 BE)
//!   keys      (req key, resp key) = Split()
//! exchange    POST /sealed
//!   header    0x02 || session_id(16) || request_id (u64 BE; from 1, each used once)
//!   request   header || AES-256-GCM(req key, nonce = request_id || 0u32, aad = header, inner)
//!   response  frames, each u32 BE length || AES-256-GCM(resp key,
//!             nonce = request_id || frame index (u32 BE, from 0), aad = header, kind || data)
//!             kind 0 = head (JSON), 1 = body bytes, 2 = end; no end frame = cut short
//!   inner     u32 BE head length || head (JSON) || body
//! ```
//!
//! The handshake is hybrid by default ([`PostQuantum`], [`crate::hybrid`]). A
//! classic session opened because a node refused it first asks the node,
//! inside that session, whether it has the hybrid handshake
//! ([`crate::hybrid::CAPABILITIES_HEADER`]), and is dropped with
//! [`DowngradeDetected`] when it does
//! ([Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)).
//!
//! Nodes up to 1.0.0-rc.24 served the two at `/sealed/v2/handshake` and
//! `/sealed/v2` only; this client does not reach them. Every node from
//! 1.0.0-rc.25 serves the paths above.
//!
//! WebSockets cannot be sealed: an upgrade cannot cross a POST.

use core::time::Duration;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use eyre::{bail, eyre, Result, WrapErr};
use futures_util::{Stream, StreamExt};
use reqwest::header::{HeaderValue, CONTENT_TYPE, RETRY_AFTER};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use url::Url;
use zeroize::Zeroizing;

use crate::hybrid::{
    Initiator, CAPABILITIES_HEADER, CIPHERTEXT_LEN, HANDSHAKE_CAPABILITY,
    HYBRID_IDENTIFIED_VERSION, HYBRID_PROLOGUE, HYBRID_VERSION,
};
use crate::identity::{StaticKey, IDENTIFIED_VERSION};

/// How many times a handshake refused `busy` is tried again before the
/// refusal is returned, and the longest pause between tries.
const HANDSHAKE_BUSY_RETRIES: u32 = 5;
const MAX_HANDSHAKE_BACKOFF: Duration = Duration::from_secs(4);

/// How long a client waits before it tries a refused handshake again: the longer of the
/// node's `Retry-After` (`asked`) and the client's own `backoff`, plus up to half of that
/// at random.
fn handshake_pause(asked: Duration, backoff: Duration) -> Duration {
    let base = asked.max(backoff);
    let jitter = base.mul_f64(rand::random::<f64>() / 2.0);
    base + jitter
}

/// Produces the transport key a sealed session is opened to, after verifying
/// the node's attestation. Called on first use and again after a node restart.
pub trait Attest: Send + Sync + std::fmt::Debug {
    fn attest_transport_key<'a>(
        &'a self,
        http: &'a reqwest::Client,
        api_url: &'a Url,
    ) -> futures_util::future::BoxFuture<'a, Result<[u8; 32]>>;
}

/// `api_url` with `path` appended to its path (keeps a reverse-proxy mount); a `?query` in
/// `path` stays the query.
pub fn resolve_path(api_url: &Url, path: &str) -> Result<Url> {
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    let mut url = api_url.clone();
    let base = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{base}/{}", path.trim_start_matches('/')));
    url.set_query(query);
    Ok(url)
}

/// Read at most `cap` bytes of a body.
pub async fn read_body_capped(response: reqwest::Response, cap: usize) -> Result<Vec<u8>> {
    let mut stream = response.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if out.len() + chunk.len() > cap {
            bail!("response body larger than {cap} bytes");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Where a session is opened, under the node's base URL.
pub const HANDSHAKE_PATH: &str = "sealed/handshake";
/// Where sealed requests are posted, under the node's base URL.
pub const SEALED_PATH: &str = "sealed";
/// Content type of every sealed body.
pub const SEALED_CONTENT_TYPE: &str = "application/vnd.calimero.sealed";

const VERSION: u8 = 2;
const NOISE_PARAMS: &str = "Noise_NK_25519_AESGCM_SHA256";
const NOISE_PARAMS_IDENTIFIED: &str = "Noise_IK_25519_AESGCM_SHA256";
const PROLOGUE: &[u8] = b"calimero/sealed-http/v2";
const SESSION_ID_LEN: usize = 16;
/// `version || session_id || request_id`, a request's AAD and its frames'.
const HEADER_LEN: usize = 1 + SESSION_ID_LEN + 8;
/// Noise message 1 of NK: the client's ephemeral key and an empty payload's tag.
const MESSAGE_1_LEN: usize = 32 + 16;
/// Noise message 1 of IK: ephemeral key, sealed static key, empty payload's tag.
const IDENTIFIED_MESSAGE_1_LEN: usize = 32 + 32 + 16 + 16;
const FRAME_HEAD: u8 = 0;
const FRAME_DATA: u8 = 1;
const FRAME_END: u8 = 2;
/// The largest frame the node sends: a kind byte, at most 64 KiB of data, a
/// tag. A larger one is refused before it is buffered, so a proxy cannot make
/// the client hold an unbounded frame it has yet to authenticate.
const MAX_FRAME_LEN: usize = 1 + 64 * 1024 + 16;
/// Far more than a handshake reply (69 bytes, 1637 with an ML-KEM ciphertext) ever is.
const MAX_HANDSHAKE_REPLY: usize = 4096;
/// A refusal is a small JSON error.
const MAX_REFUSAL: usize = 64 * 1024;
/// Open a new session this long before the node would drop the current one.
const RENEW_BEFORE: Duration = Duration::from_secs(60);
/// Longest pause honoured when the node asks to retry a handshake later.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(5);
/// What a client asks, inside a classic session it opened after a refused
/// hybrid handshake, before anything of its caller's: a cheap route every node
/// serves, whose sealed answer names the node's [`CAPABILITIES_HEADER`].
const PROBE_PATH: &str = "/health";
/// The probe's answer is a small JSON document; more is not read.
const MAX_PROBE_BODY: usize = 64 * 1024;
/// Responses these statuses carry have no body, and the node sends none.
const NULL_BODY_STATUSES: [u16; 4] = [101, 204, 205, 304];

/// The node refused the envelope itself, before anything inside it ran.
#[derive(Debug, thiserror::Error)]
#[error("sealed request refused: {message}")]
pub struct SealedRefusal {
    /// The HTTP status of the refusal.
    pub status: u16,
    /// The node's refusal code (`unknown_session`, `busy`, ...), when the
    /// refusal came from the node rather than from something in front of it.
    pub code: Option<String>,
    pub message: String,
    /// How long the node asked to wait before trying again, if it did.
    pub retry_after: Option<Duration>,
}

/// The node no longer holds the transport key this client was given: it
/// restarted, and its new key has to be attested.
#[derive(Debug, thiserror::Error)]
#[error("the node no longer holds the attested transport key; attest again for the current one")]
pub struct StaleTransportKey;

/// A node refused the hybrid handshake as a release before it does, yet its
/// sealed answer in the classic session that followed names the hybrid
/// handshake ([`CAPABILITIES_HEADER`]): someone on the path forged the
/// refusal to record a session a quantum computer could open later. The
/// classic session is dropped before anything of the caller's is sent in it
/// ([Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)).
#[derive(Debug, thiserror::Error)]
#[error(
    "a refusal of the hybrid handshake was forged on the path (the node has it); the classic \
     session it forced was dropped unused"
)]
pub struct DowngradeDetected;

/// Whether a session's keys also come from an ML-KEM-1024 exchange
/// ([`crate::hybrid`]), so a handshake recorded now stays closed to a quantum
/// computer later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PostQuantum {
    /// X25519 alone (handshake versions 2 and 3).
    Off,
    /// Hybrid, and classic with a node that refuses it (a release before the
    /// hybrid handshake). The refusal comes in the clear, so before the
    /// classic session carries anything of the caller's it asks the node,
    /// inside that session, whether it has the hybrid handshake; a node that
    /// says so had its refusal forged, and the session is dropped with
    /// [`DowngradeDetected`]. Asked again whenever the node's transport key
    /// changes (it restarted).
    #[default]
    Prefer,
    /// Hybrid only: a node that refuses it is not talked to.
    Require,
}

/// Seals every request to a node's attested transport key.
#[derive(Debug)]
pub struct SealedTransport {
    api_url: Url,
    http: reqwest::Client,
    key: KeySource,
    /// The static key a node identifies itself with to a peer, if this is a
    /// node's channel to a peer.
    identity: Option<StaticKey>,
    post_quantum: PostQuantum,
    state: Mutex<State>,
}

#[derive(Debug)]
enum KeySource {
    /// A key verified some other way; a restarted node surfaces as
    /// [`StaleTransportKey`].
    Fixed([u8; 32]),
    /// Attested on first use and again whenever the node restarts.
    Attested(Arc<dyn Attest>),
}

#[derive(Debug, Default)]
struct State {
    transport_key: Option<[u8; 32]>,
    session: Option<Arc<Session>>,
    /// The node holding `transport_key` refused the hybrid handshake, and
    /// said inside a classic session that it has none.
    classic_only: bool,
}

impl SealedTransport {
    /// Seal to the transport key of the node at `api_url`, attested with
    /// `attestor` before the first request and again after the node restarts.
    /// Envelopes travel over `http`; nothing about it needs trusting.
    #[must_use]
    pub fn attested(api_url: Url, http: reqwest::Client, attestor: Arc<dyn Attest>) -> Self {
        Self::with_source(api_url, http, KeySource::Attested(attestor))
    }

    /// Seal to a transport key verified some other way. A restarted node
    /// holds a new key, and then every request fails with
    /// [`StaleTransportKey`]; [`Self::attested`] handles that itself.
    #[must_use]
    pub fn with_key(api_url: Url, http: reqwest::Client, transport_public_key: [u8; 32]) -> Self {
        Self::with_source(api_url, http, KeySource::Fixed(transport_public_key))
    }

    /// [`Self::attested`] for a node calling a peer: each session is opened
    /// identified (Noise IK) with `key`, this node's own transport key, so the
    /// peer knows which attested node calls.
    #[must_use]
    pub fn identified_as(
        api_url: Url,
        http: reqwest::Client,
        attestor: Arc<dyn Attest>,
        key: StaticKey,
    ) -> Self {
        let mut transport = Self::with_source(api_url, http, KeySource::Attested(attestor));
        transport.identity = Some(key);
        transport
    }

    fn with_source(api_url: Url, http: reqwest::Client, key: KeySource) -> Self {
        Self {
            api_url,
            http,
            key,
            identity: None,
            post_quantum: PostQuantum::default(),
            state: Mutex::new(State::default()),
        }
    }

    /// Whether sessions also agree an ML-KEM key; [`PostQuantum::Prefer`]
    /// unless set.
    #[must_use]
    pub const fn post_quantum(mut self, mode: PostQuantum) -> Self {
        self.post_quantum = mode;
        self
    }

    /// Send `request` sealed, and open its response.
    ///
    /// A request for a URL outside the node's base URL is refused rather than
    /// sent in the clear, and so is one whose body is a stream: sealing needs
    /// the whole body.
    ///
    /// # Errors
    /// When the request cannot be sealed, the node refuses the envelope, or the
    /// response does not open.
    pub async fn execute(&self, request: reqwest::Request) -> Result<reqwest::Response> {
        let (head, body) = self.unwrap(&request)?;
        let session = self.current_session().await?;
        match self.send_in(&session, &head, &body).await {
            // Refused before anything in it ran, so it is safe to send again
            // under a new session: the node forgot this one (it restarted, or
            // dropped it to make room).
            Err(err) if refusal_code(&err) == Some("unknown_session") => {
                let session = self.renew(&session).await?;
                self.send_in(&session, &head, &body).await
            }
            outcome => outcome,
        }
    }

    /// The inner request's head and body: the path is relative to the node's
    /// base URL, as the node routes it under the mount the envelope arrived on.
    fn unwrap(&self, request: &reqwest::Request) -> Result<(RequestHead, Vec<u8>)> {
        let url = request.url();
        let base_path = self.api_url.path().trim_end_matches('/');
        let within = url.scheme() == self.api_url.scheme()
            && url.host_str() == self.api_url.host_str()
            && url.port_or_known_default() == self.api_url.port_or_known_default()
            && url
                .path()
                .strip_prefix(base_path)
                .is_some_and(|rest| rest.starts_with('/'));
        if !within {
            bail!(
                "refusing to send {url} outside the sealed node at {}",
                self.api_url
            );
        }
        let mut path = url.path()[base_path.len()..].to_owned();
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        let headers = request
            .headers()
            .iter()
            .map(|(name, value)| {
                value
                    .to_str()
                    .map(|value| (name.as_str().to_owned(), value.to_owned()))
                    .map_err(|_| eyre!("header {name} is not text, so it cannot be sealed"))
            })
            .collect::<Result<_>>()?;
        let body = match request.body() {
            None => Vec::new(),
            Some(body) => body
                .as_bytes()
                .ok_or_else(|| eyre!("a streamed body cannot be sealed"))?
                .to_vec(),
        };
        Ok((
            RequestHead {
                method: request.method().as_str().to_owned(),
                path,
                headers,
            },
            body,
        ))
    }

    /// Attest the node and open a session now unless one is open, so the
    /// next request need not. Run where no deadline cuts it short: the
    /// attestation can take longer than a request may (a TDX quote's collateral
    /// comes from Intel), and one dropped halfway leaves nothing to reuse.
    ///
    /// # Errors
    /// When the node cannot be attested or refuses the handshake.
    pub async fn connect(&self) -> Result<()> {
        self.current_session().await.map(|_| ())
    }

    /// Whether a session is open and not about to lapse. `false` while another
    /// request holds the session state, which is only for a moment.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.state.try_lock().is_ok_and(|state| {
            state
                .session
                .as_ref()
                .is_some_and(|s| Instant::now() < s.renew_at)
        })
    }

    /// The session to use now, opened if there is none or it is about to lapse.
    async fn current_session(&self) -> Result<Arc<Session>> {
        let mut state = self.state.lock().await;
        if let Some(session) = &state.session {
            if Instant::now() < session.renew_at {
                return Ok(Arc::clone(session));
            }
        }
        self.open_session(&mut state).await
    }

    /// Replace `stale` with a new session, unless another request already has:
    /// concurrent requests that all find it forgotten open one between them.
    async fn renew(&self, stale: &Arc<Session>) -> Result<Arc<Session>> {
        let mut state = self.state.lock().await;
        if let Some(session) = &state.session {
            if !Arc::ptr_eq(session, stale) {
                return Ok(Arc::clone(session));
            }
        }
        self.open_session(&mut state).await
    }

    async fn open_session(&self, state: &mut State) -> Result<Arc<Session>> {
        state.session = None;
        let key = match state.transport_key {
            Some(key) => key,
            None => self.transport_key().await?,
        };
        state.transport_key = Some(key);
        let session = match self.handshake(&key, &mut state.classic_only).await {
            Err(err) if err.downcast_ref::<StaleTransportKey>().is_some() => {
                let KeySource::Attested(_) = &self.key else {
                    return Err(err);
                };
                // The node restarted: attest its new key, through the same
                // verifier, and open the session to that. A restart may have
                // brought a release with the hybrid handshake: ask again.
                state.transport_key = None;
                state.classic_only = false;
                let key = self.transport_key().await?;
                state.transport_key = Some(key);
                self.handshake(&key, &mut state.classic_only).await?
            }
            outcome => outcome?,
        };
        state.session = Some(Arc::clone(&session));
        Ok(session)
    }

    async fn transport_key(&self) -> Result<[u8; 32]> {
        match &self.key {
            KeySource::Fixed(key) => Ok(*key),
            KeySource::Attested(attestor) => {
                attestor
                    .attest_transport_key(&self.http, &self.api_url)
                    .await
            }
        }
    }

    /// [`Self::handshake_busy`] hybrid as [`PostQuantum`] asks, falling back
    /// to classic with a node that refuses it under [`PostQuantum::Prefer`],
    /// once [`Self::probe`] found the refusal genuine.
    async fn handshake(
        &self,
        transport_key: &[u8; 32],
        classic_only: &mut bool,
    ) -> Result<Arc<Session>> {
        let hybrid = match self.post_quantum {
            PostQuantum::Off => false,
            PostQuantum::Require => true,
            PostQuantum::Prefer => !*classic_only,
        };
        if !hybrid {
            return self
                .handshake_busy(transport_key, false)
                .await
                .map(Arc::new);
        }
        match self.handshake_busy(transport_key, true).await {
            // A release before the hybrid handshake reads at most a classic
            // handshake's length and answers `malformed`, or names the version
            // it does not know.
            Err(err)
                if self.post_quantum == PostQuantum::Prefer
                    && matches!(
                        refusal_code(&err),
                        Some("malformed" | "unsupported_version")
                    ) =>
            {
                let session = Arc::new(self.handshake_busy(transport_key, false).await?);
                self.probe(&session).await?;
                *classic_only = true;
                Ok(session)
            }
            outcome => outcome.map(Arc::new),
        }
    }

    /// Ask the node, inside the classic `session` opened after a refused
    /// hybrid handshake, whether it has the hybrid handshake: a refusal comes
    /// in the clear, the answer's head under the session keys. One that names
    /// it ([`CAPABILITIES_HEADER`]) proves the refusal forged
    /// ([`DowngradeDetected`]); one that does not is a node of an earlier
    /// release. Anything but a sealed answer is an error, never a release.
    async fn probe(&self, session: &Arc<Session>) -> Result<()> {
        let head = RequestHead {
            method: "GET".to_owned(),
            path: PROBE_PATH.to_owned(),
            headers: Vec::new(),
        };
        let response = self
            .send_in(session, &head, &[])
            .await
            .wrap_err("the node did not answer whether it has the hybrid handshake")?;
        let hybrid = response
            .headers()
            .get_all(CAPABILITIES_HEADER)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|token| token.trim() == HANDSHAKE_CAPABILITY);
        // Read to its end so the connection can be used again; the head is
        // all that counts, and it opened.
        let _body = read_body_capped(response, MAX_PROBE_BODY).await;
        if hybrid {
            return Err(DowngradeDetected.into());
        }
        Ok(())
    }

    async fn handshake_busy(&self, transport_key: &[u8; 32], hybrid: bool) -> Result<Session> {
        // The node limits how fast sessions open. A refused handshake opened
        // nothing, so trying again is safe. The pause is the longer of the one the
        // node asks for (`Retry-After`, a second) and a backoff that doubles from a
        // second to `MAX_HANDSHAKE_BACKOFF`, plus up to half of it at random: a rush
        // of clients refused together spreads out instead of coming back in step.
        let mut backoff = Duration::from_secs(1);
        for _ in 0..HANDSHAKE_BUSY_RETRIES {
            match self.handshake_once(transport_key, hybrid).await {
                Err(err) if refusal_code(&err) == Some("busy") => {
                    let asked = err
                        .downcast_ref::<SealedRefusal>()
                        .and_then(|refusal| refusal.retry_after)
                        .unwrap_or_default();
                    tokio::time::sleep(handshake_pause(asked, backoff)).await;
                    backoff = (backoff * 2).min(MAX_HANDSHAKE_BACKOFF);
                }
                outcome => return outcome,
            }
        }
        self.handshake_once(transport_key, hybrid).await
    }

    /// One handshake: identified with this node's key (Noise IK) on a
    /// channel to a peer, else anonymous (NK); `hybrid` adds the ML-KEM-1024
    /// exchange ([`crate::hybrid`]).
    async fn handshake_once(&self, transport_key: &[u8; 32], hybrid: bool) -> Result<Session> {
        let start = |err| eyre!("failed to start the handshake: {err}");
        let prologue = if hybrid { HYBRID_PROLOGUE } else { PROLOGUE };
        let (mut noise, version, message_len) = match &self.identity {
            Some(key) => (
                noise_builder(NOISE_PARAMS_IDENTIFIED, prologue)?
                    .local_private_key(key.secret())
                    .remote_public_key(transport_key)
                    .build_initiator()
                    .map_err(start)?,
                if hybrid {
                    HYBRID_IDENTIFIED_VERSION
                } else {
                    IDENTIFIED_VERSION
                },
                IDENTIFIED_MESSAGE_1_LEN,
            ),
            None => (
                noise_builder(NOISE_PARAMS, prologue)?
                    .remote_public_key(transport_key)
                    .build_initiator()
                    .map_err(start)?,
                if hybrid { HYBRID_VERSION } else { VERSION },
                MESSAGE_1_LEN,
            ),
        };
        let kem = if hybrid {
            Some(
                Initiator::generate()
                    .map_err(|err| eyre!("failed to start the handshake: {err}"))?,
            )
        } else {
            None
        };
        let payload = match &kem {
            Some(kem) => kem
                .encapsulation_key()
                .map_err(|err| eyre!("failed to start the handshake: {err}"))?,
            None => Vec::new(),
        };
        let mut message_1 = vec![0u8; message_len + payload.len()];
        let len = noise
            .write_message(&payload, &mut message_1)
            .map_err(start)?;
        let body = [&[version][..], transport_key, &message_1[..len]].concat();

        let response = self
            .http
            .post(resolve_path(&self.api_url, HANDSHAKE_PATH)?)
            .header(CONTENT_TYPE, SEALED_CONTENT_TYPE)
            .body(body)
            .send()
            .await
            .wrap_err("the node did not answer the handshake")?;
        if !is_sealed(&response) {
            return Err(refusal(response).await);
        }
        let reply = read_body_capped(response, MAX_HANDSHAKE_REPLY)
            .await
            .wrap_err("the handshake reply is malformed")?;
        finish(&mut noise, version, &reply, kem.as_ref())
    }

    async fn send_in(
        &self,
        session: &Arc<Session>,
        head: &RequestHead,
        body: &[u8],
    ) -> Result<reqwest::Response> {
        let (request_id, header, envelope) = session.seal(head, body)?;
        let response = self
            .http
            .post(resolve_path(&self.api_url, SEALED_PATH)?)
            .header(CONTENT_TYPE, SEALED_CONTENT_TYPE)
            .body(envelope)
            .send()
            .await
            .wrap_err("the node did not answer the sealed request")?;
        if !is_sealed(&response) {
            return Err(refusal(response).await);
        }
        open_response(response, Arc::clone(session), header, request_id).await
    }
}

fn noise_builder(pattern: &str, prologue: &'static [u8]) -> Result<snow::Builder<'static>> {
    let params = pattern
        .parse()
        .map_err(|err| eyre!("invalid Noise parameters: {err:?}"))?;
    Ok(snow::Builder::new(params).prologue(prologue))
}

/// Finish the handshake with the node's reply; `kem` holds the ML-KEM key
/// pair of a hybrid one, whose ciphertext follows the lifetime.
fn finish(
    noise: &mut snow::HandshakeState,
    version: u8,
    reply: &[u8],
    kem: Option<&Initiator>,
) -> Result<Session> {
    let Some((&replied, message_2)) = reply.split_first() else {
        bail!("the handshake reply is malformed");
    };
    if replied != version {
        bail!("the handshake reply is malformed");
    }
    let mut payload = vec![0u8; message_2.len()];
    let len = noise.read_message(message_2, &mut payload).map_err(|_| {
        eyre!("the handshake reply did not open: it did not come from the attested node")
    })?;
    let expected = SESSION_ID_LEN + 4 + if kem.is_some() { CIPHERTEXT_LEN } else { 0 };
    if len != expected {
        bail!("the handshake reply is malformed");
    }
    let mut id = [0u8; SESSION_ID_LEN];
    id.copy_from_slice(&payload[..SESSION_ID_LEN]);
    let mut lifetime = [0u8; 4];
    lifetime.copy_from_slice(&payload[SESSION_ID_LEN..SESSION_ID_LEN + 4]);
    let lifetime = Duration::from_secs(u32::from_be_bytes(lifetime).into());
    let hash = noise.get_handshake_hash().to_vec();
    let (request, response) = noise.dangerously_get_raw_split();
    let (request, response) = (Zeroizing::new(request), Zeroizing::new(response));
    let (request, response) = match kem {
        None => (request, response),
        Some(kem) => {
            let secret = kem
                .decapsulate(&payload[SESSION_ID_LEN + 4..len])
                .map_err(|_| eyre!("the handshake reply is malformed"))?;
            crate::hybrid::mix(&hash, &request, &response, &secret)
        }
    };
    Ok(Session {
        id,
        request_key: aead_key(&request)?,
        response_key: aead_key(&response)?,
        next_request_id: AtomicU64::new(1),
        renew_at: Instant::now() + lifetime.saturating_sub(RENEW_BEFORE),
    })
}

/// One sealed session: its id, its two keys, and the next request id.
struct Session {
    id: [u8; SESSION_ID_LEN],
    request_key: LessSafeKey,
    response_key: LessSafeKey,
    next_request_id: AtomicU64,
    renew_at: Instant,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &hex::encode(self.id))
            .finish_non_exhaustive()
    }
}

impl Session {
    fn header(&self, request_id: u64) -> [u8; HEADER_LEN] {
        let mut header = [0u8; HEADER_LEN];
        header[0] = VERSION;
        header[1..=SESSION_ID_LEN].copy_from_slice(&self.id);
        header[1 + SESSION_ID_LEN..].copy_from_slice(&request_id.to_be_bytes());
        header
    }

    /// Seal a request under the next id: the id, the header, the envelope.
    fn seal(&self, head: &RequestHead, body: &[u8]) -> Result<(u64, [u8; HEADER_LEN], Vec<u8>)> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let header = self.header(request_id);
        let head = serde_json::to_vec(head)?;
        let head_len = u32::try_from(head.len()).map_err(|_| eyre!("request head too large"))?;
        let mut sealed = Vec::with_capacity(HEADER_LEN + 4 + head.len() + body.len() + 16);
        sealed.extend_from_slice(&header);
        let mut inner = Vec::with_capacity(4 + head.len() + body.len() + 16);
        inner.extend_from_slice(&head_len.to_be_bytes());
        inner.extend_from_slice(&head);
        inner.extend_from_slice(body);
        self.request_key
            .seal_in_place_append_tag(nonce(request_id, 0), Aad::from(&header), &mut inner)
            .map_err(|_| eyre!("failed to seal the request"))?;
        sealed.extend_from_slice(&inner);
        Ok((request_id, header, sealed))
    }
}

fn aead_key(key: &[u8; 32]) -> Result<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| eyre!("invalid session key"))
}

/// `request_id || index`, as the node numbers them.
fn nonce(request_id: u64, index: u32) -> Nonce {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[..8].copy_from_slice(&request_id.to_be_bytes());
    nonce[8..].copy_from_slice(&index.to_be_bytes());
    Nonce::assume_unique_for_key(nonce)
}

#[derive(Debug, Serialize)]
struct RequestHead {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

#[derive(Debug, Deserialize)]
struct ResponseHead {
    status: u16,
    headers: Vec<(String, String)>,
}

/// Open a sealed response as it streams: wait for its head, then hand back a
/// response whose body opens each frame as it arrives. A frame that does not
/// open, arrives out of order, or a stream that stops before its end frame
/// errors the body rather than passing anything unauthenticated on.
async fn open_response(
    response: reqwest::Response,
    session: Arc<Session>,
    header: [u8; HEADER_LEN],
    request_id: u64,
) -> Result<reqwest::Response> {
    let mut frames = Frames {
        bytes: response.bytes_stream().boxed(),
        buffer: Vec::new(),
        session,
        header,
        request_id,
        index: 0,
    };
    let Some((FRAME_HEAD, head)) = frames.next().await? else {
        bail!("the sealed response is malformed");
    };
    let head: ResponseHead =
        serde_json::from_slice(&head).wrap_err("the sealed response head is malformed")?;

    let mut builder = http::Response::builder().status(head.status);
    for (name, value) in &head.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let body = if NULL_BODY_STATUSES.contains(&head.status) {
        reqwest::Body::from(Vec::new())
    } else {
        reqwest::Body::wrap_stream(frames.into_body())
    };
    let response = builder
        .body(body)
        .wrap_err("the sealed response head is malformed")?;
    Ok(reqwest::Response::from(response))
}

/// The length-prefixed frames of a sealed response, opened in order.
struct Frames {
    bytes: futures_util::stream::BoxStream<'static, reqwest::Result<Bytes>>,
    buffer: Vec<u8>,
    session: Arc<Session>,
    header: [u8; HEADER_LEN],
    request_id: u64,
    index: u32,
}

impl Frames {
    /// The next frame's kind and data, or `None` when the stream ends.
    async fn next(&mut self) -> Result<Option<(u8, Vec<u8>)>> {
        if !self.fill(4).await? {
            return Ok(None);
        }
        let mut len = [0u8; 4];
        len.copy_from_slice(&self.buffer[..4]);
        let len = usize::try_from(u32::from_be_bytes(len))?;
        if len > MAX_FRAME_LEN {
            bail!("the sealed response is malformed: a frame is larger than the node sends");
        }
        if !self.fill(4 + len).await? {
            return Ok(None);
        }
        let mut frame: Vec<u8> = self.buffer.drain(..4 + len).skip(4).collect();
        let plain = self
            .session
            .response_key
            .open_in_place(
                nonce(self.request_id, self.index),
                Aad::from(&self.header),
                &mut frame,
            )
            .map_err(|_| {
                eyre!(
                    "a sealed response frame did not open: it was not sealed by the attested node"
                )
            })?;
        self.index = self
            .index
            .checked_add(1)
            .ok_or_else(|| eyre!("the sealed response has too many frames"))?;
        let Some((&kind, data)) = plain.split_first() else {
            bail!("the sealed response is malformed");
        };
        Ok(Some((kind, data.to_vec())))
    }

    /// Buffer at least `len` bytes; false when the stream ends first.
    async fn fill(&mut self, len: usize) -> Result<bool> {
        while self.buffer.len() < len {
            match self.bytes.next().await {
                Some(chunk) => self.buffer.extend_from_slice(&chunk?),
                None => return Ok(false),
            }
        }
        Ok(true)
    }

    /// The body: data frames until the end frame.
    fn into_body(self) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
        futures_util::stream::unfold(Some(self), |frames| async move {
            let mut frames = frames?;
            let item = match frames.next().await {
                Ok(Some((FRAME_DATA, data))) => Ok(Bytes::from(data)),
                Ok(Some((FRAME_END, _))) => return None,
                Ok(Some(_)) => Err(io::Error::other("the sealed response is malformed")),
                Ok(None) => Err(io::Error::other("the sealed response was cut short")),
                Err(err) => Err(io::Error::other(err.to_string())),
            };
            // After an error nothing more is read: what follows is not trusted.
            let next = item.is_ok().then_some(frames);
            Some((item, next))
        })
    }
}

fn is_sealed(response: &reqwest::Response) -> bool {
    response.headers().get(CONTENT_TYPE) == Some(&HeaderValue::from_static(SEALED_CONTENT_TYPE))
}

/// The error a refused envelope becomes: [`StaleTransportKey`] when the node
/// has a new key, else a [`SealedRefusal`].
async fn refusal(response: reqwest::Response) -> eyre::Report {
    #[derive(Deserialize)]
    struct Body {
        error: Detail,
    }
    #[derive(Deserialize)]
    struct Detail {
        code: Option<String>,
        message: Option<String>,
    }

    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(|secs| Duration::from_secs(secs).min(MAX_RETRY_AFTER));
    // Not the node's JSON refusal (a proxy's error page, most likely): the
    // status is all that can honestly be reported.
    let detail = read_body_capped(response, MAX_REFUSAL)
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<Body>(&body).ok())
        .map(|body| body.error);
    let code = detail.as_ref().and_then(|detail| detail.code.clone());
    if code.as_deref() == Some("stale_transport_key") {
        return StaleTransportKey.into();
    }
    let message = detail
        .and_then(|detail| detail.message)
        .unwrap_or_else(|| format!("HTTP {status}"));
    SealedRefusal {
        status,
        code,
        message,
        retry_after,
    }
    .into()
}

fn refusal_code(err: &eyre::Report) -> Option<&str> {
    err.downcast_ref::<SealedRefusal>()
        .and_then(|refusal| refusal.code.as_deref())
}

#[cfg(test)]
mod pause_tests {
    use super::*;

    #[test]
    fn a_query_in_the_path_stays_a_query() {
        let base: Url = "https://node.test/mount".parse().unwrap();
        let url = resolve_path(&base, "internal/x/1?contentType=image%2Fpng").unwrap();
        assert_eq!(url.path(), "/mount/internal/x/1");
        assert_eq!(url.query(), Some("contentType=image%2Fpng"));
        assert_eq!(resolve_path(&base, "a/b").unwrap().query(), None);
    }

    /// A refused handshake waits at least the longer of the node's `Retry-After` and the
    /// client's backoff, which grows to `MAX_HANDSHAKE_BACKOFF` while the node keeps
    /// answering one second, and never past half again of it: two clients refused at
    /// once do not come back in step.
    #[test]
    fn a_refused_handshake_waits_its_backoff_with_jitter_whatever_retry_after_says() {
        let one = Duration::from_secs(1);
        let mut backoff = one;
        let mut pauses = Vec::new();
        for _ in 0..HANDSHAKE_BUSY_RETRIES {
            let pause = handshake_pause(one, backoff);
            assert!(
                pause >= backoff && pause <= backoff.mul_f64(1.5),
                "{pause:?} for {backoff:?}"
            );
            pauses.push(pause);
            backoff = (backoff * 2).min(MAX_HANDSHAKE_BACKOFF);
        }
        assert!(
            pauses.last().unwrap() >= &MAX_HANDSHAKE_BACKOFF,
            "{pauses:?}"
        );
        let spread: std::collections::BTreeSet<_> =
            (0..20).map(|_| handshake_pause(one, one)).collect();
        assert!(spread.len() > 1, "no jitter: {spread:?}");
    }
}
