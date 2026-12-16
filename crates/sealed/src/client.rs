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
use reqwest::StatusCode;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use url::Url;
use zeroize::Zeroizing;

use crate::cookie::{is_well_formed, HANDSHAKE_COOKIE_HEADER};
use crate::identity::{unix_secs, PeerProofKey, StaticKey, IDENTIFIED_VERSION, PEER_PROOF_HEADER};
use crate::server::RENEW_PATH;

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
/// The inner header of a resend after `unknown_session`, and what its proof
/// is bound to (the server's [`crate::server::RESEND_OF_HEADER`]).
const RESEND_OF_HEADER: &str = "x-calimero-sealed-resend-of";
const RESEND_LABEL: &[u8] = b"calimero.sealed.resend.v1\0";
const RESEND_INDEX: u32 = u32::MAX;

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
/// Far more than a handshake reply (69 bytes) ever is.
const MAX_HANDSHAKE_REPLY: usize = 1024;
/// A refusal is a small JSON error.
const MAX_REFUSAL: usize = 64 * 1024;
/// Open a new session this long before the node would drop the current one.
const RENEW_BEFORE: Duration = Duration::from_secs(60);
/// Longest pause honoured when the node asks to retry a handshake later.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(5);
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

/// Seals every request to a node's attested transport key.
#[derive(Debug)]
pub struct SealedTransport {
    api_url: Url,
    http: reqwest::Client,
    key: KeySource,
    /// The static key a node identifies itself with to a peer, and the key it
    /// proves itself a node of the cluster with, if this is a node's channel
    /// to a peer.
    identity: Option<(StaticKey, PeerProofKey)>,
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
    /// peer knows which attested node calls, and each handshake carries a
    /// proof under `proof`, the cluster's peer proof key, so the peer charges
    /// it to its peers' handshake budget rather than strangers'.
    #[must_use]
    pub fn identified_as(
        api_url: Url,
        http: reqwest::Client,
        attestor: Arc<dyn Attest>,
        key: StaticKey,
        proof: PeerProofKey,
    ) -> Self {
        let mut transport = Self::with_source(api_url, http, KeySource::Attested(attestor));
        transport.identity = Some((key, proof));
        transport
    }

    fn with_source(api_url: Url, http: reqwest::Client, key: KeySource) -> Self {
        Self {
            api_url,
            http,
            key,
            identity: None,
            state: Mutex::new(State::default()),
        }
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
        let (request_id, outcome) = self.send_in(&session, &head, &body).await;
        match (request_id, outcome) {
            // The node forgot the session (it restarted, or dropped it to make
            // room), so the request did not run. But that refusal travels in
            // the clear: a relay can forge it after the node ran the request.
            // So the resend names the request it repeats, and the node runs it
            // only if the original cannot have run; and once the original
            // session's lifetime may be over, when the node keeps nothing of
            // it, it is not sent again at all.
            (Some(request_id), Err(err)) if refusal_code(&err) == Some("unknown_session") => {
                if Instant::now() >= session.expires {
                    return Err(err.wrap_err(
                        "the sealed session lapsed with a request in it, which may have run; \
                         it was not sent again",
                    ));
                }
                let mut head = head;
                head.headers
                    .push((RESEND_OF_HEADER.to_owned(), session.resend_of(request_id)?));
                let session = self.renew(&session).await?;
                self.send_in(&session, &head, &body).await.1
            }
            (_, outcome) => outcome,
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
        self.renew_or_open(&mut state).await
    }

    /// A session about to lapse renews itself inside itself, once, on the
    /// node's separate renewal budget; a node that refuses or does not know
    /// the route, or a session already over, gets the usual handshake.
    async fn renew_or_open(&self, state: &mut State) -> Result<Arc<Session>> {
        let old = state.session.clone();
        let key = state.transport_key;
        if let (Some(old), Some(key), None) = (old, key, &self.identity) {
            if Instant::now() < old.expires {
                if let Ok(session) = self.renew_in(&old, &key).await {
                    let session = Arc::new(session);
                    state.session = Some(Arc::clone(&session));
                    return Ok(session);
                }
            }
        }
        self.open_session(state).await
    }

    /// A new session from a fresh NK handshake sent as a sealed request in
    /// `old`; nothing of `old`'s keys goes into it.
    async fn renew_in(&self, old: &Arc<Session>, transport_key: &[u8; 32]) -> Result<Session> {
        let sent = Instant::now();
        let (mut noise, body) = self.start_handshake(transport_key)?;
        let head = RequestHead {
            method: "POST".to_owned(),
            path: RENEW_PATH.to_owned(),
            headers: Vec::new(),
        };
        let response = self.send_in(old, &head, &body).await.1?;
        if response.status() != 200 {
            bail!("the node did not renew the session in place");
        }
        let reply = read_body_capped(response, MAX_HANDSHAKE_REPLY).await?;
        finish(&mut noise, VERSION, &reply, sent)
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
        let session = match self.handshake(&key).await {
            Err(err) if err.downcast_ref::<StaleTransportKey>().is_some() => {
                let KeySource::Attested(_) = &self.key else {
                    return Err(err);
                };
                // The node restarted: attest its new key, through the same
                // verifier, and open the session to that.
                state.transport_key = None;
                let key = self.transport_key().await?;
                state.transport_key = Some(key);
                self.handshake(&key).await?
            }
            outcome => outcome?,
        };
        let session = Arc::new(session);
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

    async fn handshake(&self, transport_key: &[u8; 32]) -> Result<Session> {
        // The node limits how fast sessions open. A refused handshake opened
        // nothing, so trying again is safe. The pause is the longer of the one the
        // node asks for (`Retry-After`, a second) and a backoff that doubles from a
        // second to `MAX_HANDSHAKE_BACKOFF`, plus up to half of it at random: a rush
        // of clients refused together spreads out instead of coming back in step.
        let mut backoff = Duration::from_secs(1);
        for _ in 0..HANDSHAKE_BUSY_RETRIES {
            match self.handshake_once(transport_key).await {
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
        self.handshake_once(transport_key).await
    }

    /// One handshake: identified with this node's key (Noise IK) on a
    /// channel to a peer, else anonymous (NK).
    async fn handshake_once(&self, transport_key: &[u8; 32]) -> Result<Session> {
        // The node starts the session's lifetime after this: counting from
        // here never puts its end later than the node's.
        let sent = Instant::now();
        let (mut noise, body) = self.start_handshake(transport_key)?;
        let version = body[0];
        let mut response = self.send_handshake(&body, None).await?;
        // A node under load asks for its cookie before it does the work: send
        // the same handshake again with it, once.
        if let Some(cookie) = handshake_cookie(&response) {
            response = self.send_handshake(&body, Some(&cookie)).await?;
        }
        if !is_sealed(&response) {
            return Err(refusal(response).await);
        }
        let reply = read_body_capped(response, MAX_HANDSHAKE_REPLY)
            .await
            .wrap_err("the handshake reply is malformed")?;
        finish(&mut noise, version, &reply, sent)
    }

    /// Noise message 1 and the handshake request body around it: identified
    /// with this node's key (IK) on a channel to a peer, else anonymous (NK).
    fn start_handshake(&self, transport_key: &[u8; 32]) -> Result<(snow::HandshakeState, Vec<u8>)> {
        let start = |err| eyre!("failed to start the handshake: {err}");
        let (mut noise, version, message_len) = match &self.identity {
            Some((key, _)) => (
                noise_builder(NOISE_PARAMS_IDENTIFIED)?
                    .local_private_key(key.secret())
                    .and_then(|b| b.remote_public_key(transport_key))
                    .and_then(snow::Builder::build_initiator)
                    .map_err(start)?,
                IDENTIFIED_VERSION,
                IDENTIFIED_MESSAGE_1_LEN,
            ),
            None => (
                noise_builder(NOISE_PARAMS)?
                    .remote_public_key(transport_key)
                    .and_then(snow::Builder::build_initiator)
                    .map_err(start)?,
                VERSION,
                MESSAGE_1_LEN,
            ),
        };
        let mut message_1 = vec![0u8; message_len];
        let len = noise.write_message(&[], &mut message_1).map_err(start)?;
        let body = [&[version][..], transport_key, &message_1[..len]].concat();
        Ok((noise, body))
    }

    async fn send_handshake(&self, body: &[u8], cookie: Option<&str>) -> Result<reqwest::Response> {
        let mut request = self
            .http
            .post(resolve_path(&self.api_url, HANDSHAKE_PATH)?)
            .header(CONTENT_TYPE, SEALED_CONTENT_TYPE);
        if let Some((_, proof)) = &self.identity {
            request = request.header(PEER_PROOF_HEADER, proof.prove(unix_secs(), body));
        }
        if let Some(cookie) = cookie {
            request = request.header(HANDSHAKE_COOKIE_HEADER, cookie);
        }
        request
            .body(body.to_vec())
            .send()
            .await
            .wrap_err("the node did not answer the handshake")
    }

    /// Send the request in `session`: the request id it was sealed under, if
    /// it was, and the outcome.
    async fn send_in(
        &self,
        session: &Arc<Session>,
        head: &RequestHead,
        body: &[u8],
    ) -> (Option<u64>, Result<reqwest::Response>) {
        let (request_id, header, envelope) = match session.seal(head, body) {
            Ok(sealed) => sealed,
            Err(err) => return (None, Err(err)),
        };
        let outcome = async {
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
        .await;
        (Some(request_id), outcome)
    }
}

fn noise_builder(pattern: &str) -> Result<snow::Builder<'static>> {
    let params = pattern
        .parse()
        .map_err(|err| eyre!("invalid Noise parameters: {err:?}"))?;
    snow::Builder::new(params)
        .prologue(PROLOGUE)
        .map_err(|err| eyre!("invalid Noise prologue: {err}"))
}

/// Finish the handshake with the node's reply.
fn finish(
    noise: &mut snow::HandshakeState,
    version: u8,
    reply: &[u8],
    sent: Instant,
) -> Result<Session> {
    let Some((&replied, message_2)) = reply.split_first() else {
        bail!("the handshake reply is malformed");
    };
    if replied != version {
        bail!("the handshake reply is malformed");
    }
    let mut payload = [0u8; 64];
    let len = noise.read_message(message_2, &mut payload).map_err(|_| {
        eyre!("the handshake reply did not open: it did not come from the attested node")
    })?;
    if len != SESSION_ID_LEN + 4 {
        bail!("the handshake reply is malformed");
    }
    let mut id = [0u8; SESSION_ID_LEN];
    id.copy_from_slice(&payload[..SESSION_ID_LEN]);
    let mut lifetime = [0u8; 4];
    lifetime.copy_from_slice(&payload[SESSION_ID_LEN..len]);
    let lifetime = Duration::from_secs(u32::from_be_bytes(lifetime).into());
    let (request, response) = noise.dangerously_get_raw_split();
    let (request, response) = (Zeroizing::new(request), Zeroizing::new(response));
    Ok(Session {
        id,
        request_key: aead_key(&request)?,
        response_key: aead_key(&response)?,
        next_request_id: AtomicU64::new(1),
        renew_at: Instant::now() + lifetime.saturating_sub(RENEW_BEFORE),
        expires: sent + lifetime,
    })
}

/// One sealed session: its id, its two keys, and the next request id.
struct Session {
    id: [u8; SESSION_ID_LEN],
    request_key: LessSafeKey,
    response_key: LessSafeKey,
    next_request_id: AtomicU64,
    renew_at: Instant,
    /// No later than the node ends the session's lifetime.
    expires: Instant,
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

    /// The [`RESEND_OF_HEADER`] value of a resend of `request_id`, sent in
    /// this session.
    fn resend_of(&self, request_id: u64) -> Result<String> {
        let aad = [RESEND_LABEL, self.id.as_slice()].concat();
        let tag = self
            .request_key
            .seal_in_place_separate_tag(nonce(request_id, RESEND_INDEX), Aad::from(&aad), &mut [])
            .map_err(|_| eyre!("failed to seal the resend's proof"))?;
        Ok(format!(
            "{}.{request_id}.{}",
            hex::encode(self.id),
            hex::encode(tag.as_ref())
        ))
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

#[derive(Debug, Clone, Serialize)]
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

/// The cookie a `503` handshake answer asks to be sent back with the handshake.
fn handshake_cookie(response: &reqwest::Response) -> Option<String> {
    if response.status() != StatusCode::SERVICE_UNAVAILABLE {
        return None;
    }
    let value = response.headers().get(HANDSHAKE_COOKIE_HEADER)?;
    value
        .to_str()
        .ok()
        .filter(|cookie| is_well_formed(cookie))
        .map(str::to_owned)
}

fn is_sealed(response: &reqwest::Response) -> bool {
    response.headers().get(CONTENT_TYPE) == Some(&HeaderValue::from_static(SEALED_CONTENT_TYPE))
}

/// The error a refused envelope becomes: [`StaleTransportKey`] when the node
/// has a new key, else a [`SealedRefusal`].
async fn refusal(response: reqwest::Response) -> eyre::Report {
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
    let (code, message) = read_body_capped(response, MAX_REFUSAL)
        .await
        .map(|body| refusal_detail(&body))
        .unwrap_or_default();
    if code.as_deref() == Some("stale_transport_key") {
        return StaleTransportKey.into();
    }
    let message = message.unwrap_or_else(|| format!("HTTP {status}"));
    SealedRefusal {
        status,
        code,
        message,
        retry_after,
    }
    .into()
}

/// The code and message of a refusal's JSON body, in either envelope a node
/// answers: `{status, error: "<code>", message}`, or the one nodes released
/// before it answer, `{error: {code, message}}`. A cluster upgrades a node at
/// a time, so each answer is read by its own shape.
fn refusal_detail(body: &[u8]) -> (Option<String>, Option<String>) {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Error {
        Code(String),
        Nested {
            code: Option<String>,
            message: Option<String>,
        },
    }
    #[derive(Deserialize)]
    struct Body {
        error: Option<Error>,
        message: Option<String>,
    }

    let Ok(Body { error, message }) = serde_json::from_slice::<Body>(body) else {
        return (None, None);
    };
    match error {
        Some(Error::Code(code)) => (Some(code), message),
        Some(Error::Nested { code, message }) => (code, message),
        None => (None, message),
    }
}

fn refusal_code(err: &eyre::Report) -> Option<&str> {
    err.downcast_ref::<SealedRefusal>()
        .and_then(|refusal| refusal.code.as_deref())
}

#[cfg(test)]
impl SealedTransport {
    /// One envelope for each `(method, path, body)`, sealed in the current
    /// session (opened if there is none) without renewing it.
    pub(crate) async fn envelopes_for_test(
        &self,
        requests: &[(&str, &str, &[u8])],
    ) -> Vec<Vec<u8>> {
        let session = self.current_session().await.unwrap();
        requests
            .iter()
            .map(|(method, path, body)| {
                let head = RequestHead {
                    method: (*method).to_owned(),
                    path: (*path).to_owned(),
                    headers: Vec::new(),
                };
                session.seal(&head, body).unwrap().2
            })
            .collect()
    }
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

#[cfg(test)]
mod cookie_tests {
    use std::sync::{Arc, Mutex};

    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use axum::Router;

    use super::*;

    /// A handshake's bytes and the cookie it carried.
    type Sent = Vec<(Vec<u8>, Option<String>)>;

    const COOKIE: &str = "7.0000000000000000000000000000000000000000000000000000000000000000";

    /// A node answering every handshake `503` with `cookie`, and what it was sent.
    async fn node_answering(cookie: String) -> (Url, Arc<Mutex<Sent>>) {
        let seen: Arc<Mutex<Sent>> = Arc::default();
        let log = Arc::clone(&seen);
        let app = Router::new().route(
            "/sealed/handshake",
            post(move |headers: HeaderMap, body: Bytes| {
                let log = Arc::clone(&log);
                async move {
                    let sent = headers
                        .get(HANDSHAKE_COOKIE_HEADER)
                        .map(|value| value.to_str().unwrap().to_owned());
                    log.lock().unwrap().push((body.to_vec(), sent));
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(HANDSHAKE_COOKIE_HEADER, cookie.clone())],
                        "busy",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let _server = tokio::spawn(async move { axum::serve(listener, app).await });
        (url, seen)
    }

    /// A node that answers every handshake `503` with a cookie asked again
    /// once, not in a loop: the resend carries the same bytes and the cookie,
    /// and its refusal is the `busy` the retries handle.
    #[tokio::test]
    async fn a_handshake_refused_again_after_its_cookie_is_busy() {
        let (url, seen) = node_answering(COOKIE.to_owned()).await;
        let client = SealedTransport::with_key(url, reqwest::Client::new(), [5; 32]);
        let err = client.handshake_once(&[5; 32]).await.unwrap_err();
        assert_eq!(refusal_code(&err), None, "the node's body names no code");
        assert_eq!(err.downcast_ref::<SealedRefusal>().unwrap().status, 503);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "one resend, not a loop");
        assert_eq!(seen[0].1, None);
        assert_eq!(seen[1].1.as_deref(), Some(COOKIE));
        assert_eq!(seen[0].0, seen[1].0);
    }

    /// A cookie of another shape than the node's is not echoed.
    #[tokio::test]
    async fn a_cookie_of_the_wrong_shape_is_not_echoed() {
        let mac = "0".repeat(64);
        let long = format!("{}.{mac}", "1".repeat(21));
        let upper = format!("7.{}", "A".repeat(64));
        for cookie in ["garbage".to_owned(), "7.00".to_owned(), long, upper] {
            let (url, seen) = node_answering(cookie.clone()).await;
            let client = SealedTransport::with_key(url, reqwest::Client::new(), [5; 32]);
            let _err = client.handshake_once(&[5; 32]).await.unwrap_err();
            assert_eq!(seen.lock().unwrap().len(), 1, "{cookie}");
        }
    }
}

#[cfg(test)]
mod refusal_tests {
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::Router;
    use serde_json::{json, Value};

    use super::*;

    /// A node refusing every handshake `status` with `body`.
    async fn node_refusing(status: StatusCode, body: Value) -> Url {
        let app = Router::new().route(
            "/sealed/handshake",
            post(move || {
                let body = body.clone();
                async move { (status, axum::Json(body)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let _server = tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    async fn refused(status: StatusCode, body: Value) -> eyre::Report {
        let url = node_refusing(status, body).await;
        let client = SealedTransport::with_key(url, reqwest::Client::new(), [5; 32]);
        client.handshake_once(&[5; 32]).await.unwrap_err()
    }

    /// The envelope a node answers, and the one nodes released before it
    /// answer, are one refusal: a cluster mid-upgrade answers both.
    fn both(status: StatusCode, code: &str, message: &str) -> [Value; 2] {
        [
            json!({ "status": status.as_u16(), "error": code, "message": message }),
            json!({ "error": { "code": code, "message": message } }),
        ]
    }

    #[tokio::test]
    async fn a_stale_transport_key_is_read_from_either_envelope() {
        for body in both(StatusCode::CONFLICT, "stale_transport_key", "rotated") {
            let err = refused(StatusCode::CONFLICT, body.clone()).await;
            assert!(err.downcast_ref::<StaleTransportKey>().is_some(), "{body}");
        }
    }

    #[tokio::test]
    async fn a_refusal_reads_the_same_from_either_envelope() {
        for body in both(StatusCode::SERVICE_UNAVAILABLE, "busy", "retry shortly") {
            let err = refused(StatusCode::SERVICE_UNAVAILABLE, body.clone()).await;
            let refusal = err.downcast_ref::<SealedRefusal>().expect("a refusal");
            assert_eq!(refusal.code.as_deref(), Some("busy"), "{body}");
            assert_eq!(refusal.message, "retry shortly", "{body}");
            assert_eq!(refusal.status, 503, "{body}");
        }
    }

    #[test]
    fn a_body_in_neither_envelope_names_no_code() {
        assert_eq!(refusal_detail(b"busy"), (None, None));
        assert_eq!(refusal_detail(br#"{"error":7}"#), (None, None));
        assert_eq!(
            refusal_detail(br#"{"error":{"message":"too large"}}"#),
            (None, Some("too large".to_owned()))
        );
    }
}
