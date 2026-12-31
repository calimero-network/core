//! The runtime every route is sent through: the part of the client that is
//! not a route.
//!
//! A route layer (the one generated from the node's OpenAPI document,
//! [`crate::routes`]) knows a method, a path and what the route takes and
//! answers. Everything else is [`Transport`]: the sealed channel to a node
//! whose attestation passed the [`Policy`] first, the credential, the
//! session's refresh on a `401`, the two-round approvals (`412
//! CONFIRM_REQUIRED` with a passkey, `428 OPERATOR_SIGNATURE_REQUIRED` with the
//! operator's key: [`Transport::approved`]), error mapping ([`answer`]) and
//! server-sent events ([`Transport::events`]). `meroctl proxy` forwards plain
//! HTTP through [`Transport::send`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use calimero_sealed::client::{SealedRefusal, SealedTransport};
use futures_util::{Stream, StreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Method;
use serde_json::{json, Value};
use tokio::sync::RwLock;
use url::Url;

use crate::attest::{HttpAttestor, Policy};
use crate::route::OperatorSigner;
use crate::{Error, Passkey, Result, Session};

/// The path a session is refreshed at; a `401` there is not refreshed again.
pub(crate) const REFRESH_PATH: &str = "auth/refresh";

/// What a request carries, kept so it can be sent again after a refresh.
#[derive(Clone, Debug, Default)]
pub enum Body {
    #[default]
    Empty,
    Json(Value),
    Bytes {
        content_type: Cow<'static, str>,
        bytes: bytes::Bytes,
    },
}

/// Which credential a request carries.
#[derive(Clone, Debug, Default)]
pub enum Credential {
    /// The transport's own (an API key or a session), and a session's refresh
    /// on a `401`.
    #[default]
    Held,
    /// This `Authorization` value, sent as given and never refreshed: a
    /// caller's own credential (what `meroctl proxy` passes through).
    Authorization(HeaderValue),
    /// None.
    Anonymous,
}

/// What the operator's signature covers before the statement, and how long one is good for.
const OPERATOR_DOMAIN: &[u8] = b"calimero.operator.v1\0";
const OPERATOR_STATEMENT: Duration = Duration::from_secs(24 * 60 * 60);

/// `sign`'s `operatorProof` over the statement a `428` states in `details`. The nonce is made here
/// and not taken from the node: it names the expiry, a day from this device's clock.
fn operator_proof(details: &Value, sign: &OperatorSigner<'_>) -> Result<Value> {
    let expires = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(eyre::Report::from)?
        + OPERATOR_STATEMENT;
    let random = calimero_identity::random::<16>();
    let expires = expires.as_secs().to_be_bytes();
    let nonce = calimero_identity::b64url(&[&random[..], &expires].concat());
    let mut message = OPERATOR_DOMAIN.to_vec();
    for part in ["cluster", "subject", "method", "args"] {
        let part = details[part]
            .as_str()
            .ok_or_else(|| eyre::eyre!("the node states no `{part}` to sign"))?;
        message.extend_from_slice(part.as_bytes());
        message.push(0);
    }
    message.extend_from_slice(nonce.as_bytes());
    message.push(0);
    Ok(json!({ "nonce": nonce, "signature": hex::encode(sign(&message)) }))
}

/// One request to a node route.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: Method,
    /// Relative to the node (`apps/{app}/intents`; a leading `/` is dropped).
    /// It may carry its own query.
    pub path: String,
    /// Query parameters appended to the path's own.
    pub query: Vec<(String, String)>,
    /// Headers sent as given (`content-type` is the body's when it has one).
    pub headers: HeaderMap,
    pub body: Body,
    pub credential: Credential,
}

impl Request {
    #[must_use]
    pub fn new(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: Vec::new(),
            headers: HeaderMap::new(),
            body: Body::Empty,
            credential: Credential::Held,
        }
    }

    /// Add the query parameter `name=value` (encoded here).
    #[must_use]
    pub fn query(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.push((name.into(), value.into()));
        self
    }

    /// A JSON body.
    #[must_use]
    pub fn json(mut self, body: Value) -> Self {
        self.body = Body::Json(body);
        self
    }

    /// A raw body of `content_type`.
    #[must_use]
    pub fn bytes(
        mut self,
        content_type: impl Into<Cow<'static, str>>,
        bytes: impl Into<bytes::Bytes>,
    ) -> Self {
        self.body = Body::Bytes {
            content_type: content_type.into(),
            bytes: bytes.into(),
        };
        self
    }

    #[must_use]
    pub fn body(mut self, body: Body) -> Self {
        self.body = body;
        self
    }

    #[must_use]
    pub fn header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        let _prev = self.headers.insert(name, value);
        self
    }

    #[must_use]
    pub fn credential(mut self, credential: Credential) -> Self {
        self.credential = credential;
        self
    }

    fn relative_path(&self) -> &str {
        self.path.trim_start_matches('/')
    }

    /// Whether the body carries a passkey's approval (`confirm`), whose
    /// challenge the node spends on the first send.
    fn carries_confirm(&self) -> bool {
        matches!(&self.body, Body::Json(Value::Object(b)) if b.contains_key("confirm"))
    }

    /// The app and method of a call, the requests a leader is worth sending to: `POST
    /// apps/{app}/intents` (the body's `method`) or `apps/{app}/methods/{method}`. `None` for
    /// any other, views included: a replica answers a strong view itself after one small
    /// round to the leader, and keeps reads spread across the replicas.
    fn leader_call(&self) -> Option<(&str, &str)> {
        if self.method != Method::POST {
            return None;
        }
        let path = self.relative_path().split('?').next().unwrap_or_default();
        let (app, route) = path.strip_prefix("apps/")?.split_once('/')?;
        let method = match route.split_once('/') {
            None if route == "intents" => match &self.body {
                Body::Json(Value::Object(b)) => b.get("method").and_then(Value::as_str)?,
                _ => return None,
            },
            Some(("methods", method)) if !method.contains('/') => method,
            _ => return None,
        };
        (!app.is_empty() && !method.is_empty()).then_some((app, method))
    }

    /// What the request is about, as the holders a relay named are kept: `org:{org}` for a
    /// route under `orgs/{org}` or a `POST apps` whose body names `org`, `app:{app}` for one
    /// under `apps/{app}`. `None` for any other.
    fn subject(&self) -> Option<String> {
        let path = self.relative_path().split('?').next().unwrap_or_default();
        let mut parts = path.split('/');
        let (kind, id) = (parts.next()?, parts.next());
        match (kind, id) {
            ("orgs", Some(org)) if !org.is_empty() => Some(format!("org:{org}")),
            ("apps", Some(app)) if !app.is_empty() => Some(format!("app:{app}")),
            ("apps", None) if self.method == Method::POST => match &self.body {
                Body::Json(Value::Object(b)) => b
                    .get("org")
                    .and_then(Value::as_str)
                    .filter(|o| !o.is_empty())
                    .map(|o| format!("org:{o}")),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether this request may be sent again to another node after one failed to answer it:
    /// a read, or a call [`Self::resendable`] says may.
    fn safe_to_resend(&self) -> bool {
        self.method == Method::GET || self.method == Method::HEAD || self.resendable()
    }

    /// Whether this call may be sent again to another node after one failed to answer it: it
    /// carries its idempotency key (the node answers a second send from the first one's
    /// record), and no passkey's approval (`confirm`), whose challenge is single-use.
    fn resendable(&self) -> bool {
        matches!(
            &self.body,
            Body::Json(Value::Object(b))
                if b.get("idempotencyKey").is_some_and(Value::is_string) && !b.contains_key("confirm")
        )
    }
}

/// The `version` a `428`'s statement names in its `args` (JSON text), if any.
fn statement_version(details: &Value) -> Option<Value> {
    let args: Value = serde_json::from_str(details["args"].as_str()?).ok()?;
    args.get("version").filter(|v| v.is_u64()).cloned()
}

/// The `confirm` a request carries to answer a `412 CONFIRM_REQUIRED` whose details are `details`:
/// `passkey`'s assertion over the node's challenge.
pub(crate) fn confirmation(details: &Value, passkey: &mut dyn Passkey) -> Result<Value> {
    let challenge =
        calimero_identity::from_b64url(details["challenge"].as_str().unwrap_or_default())
            .map_err(|e| eyre::eyre!("{e}"))?;
    let assertion = passkey.get(&challenge);
    Ok(json!({ "challengeId": details["challengeId"], "assertion": assertion }))
}

/// The error a node's answer `status` with body `v` stands for, in either envelope.
pub(crate) fn api_error(status: u16, v: &Value) -> Error {
    let (code, message, details) = calimero_sealed::client::refusal_fields(v);
    let code = code.unwrap_or("ERROR").to_owned();
    let message = message.unwrap_or_default().to_owned();
    let details = details.cloned().unwrap_or(Value::Null);
    if status == 421 && code == "WRONG_NODE" {
        return Error::WrongNode { message, details };
    }
    Error::Api {
        status,
        code,
        message,
        details,
    }
}

/// `resp`'s JSON body, or the error its status stands for.
///
/// # Errors
/// [`Error::Api`] (or [`Error::WrongNode`]) for a status of 400 or more.
pub async fn answer(resp: reqwest::Response) -> Result<Value> {
    let status = resp.status().as_u16();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if status >= 400 {
        return Err(api_error(status, &v));
    }
    Ok(v)
}

/// What a request sealed and sent became: a refusal of its envelope as too
/// large (`413`) is the answer a caller acts on, the same `TOO_LARGE` the node
/// gives a body past its own limits, so it is an [`Error::Api`]. It comes back
/// in the clear, as every refusal of an envelope does: the node refuses it
/// before the request can be opened, so there is no request to seal it to.
pub(crate) fn sealed_error(e: eyre::Report) -> Error {
    match e.downcast_ref::<SealedRefusal>() {
        Some(refusal) if refusal.status == 413 => Error::Api {
            status: 413,
            code: "TOO_LARGE".to_owned(),
            message: refusal.message.clone(),
            details: Value::Null,
        },
        _ => Error::Transport(e),
    }
}

/// The response header in which a replica that does not lead an app names the node that
/// does, on a call it answered (forwarded): where [`Transport::follow_leaders`] may send the
/// method's next calls
/// ([Clients are sent to the leader](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-the-leader)).
pub const LEADER_HEADER: &str = "x-calimero-leader";

/// The response header in which a node that relayed a request names the nodes that hold the
/// organization or app it named, the one that answered first: where
/// [`Transport::send`] sends the next requests about it
/// ([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder)).
pub const HOLDERS_HEADER: &str = "x-calimero-holders";

/// Most organizations and apps whose holder a transport remembers; past it, it forgets them
/// all and learns them again from the next relayed answers.
pub const MAX_HOLDER_HINTS: usize = 1024;

/// Most apps whose leader a transport remembers, and most leader channels it keeps open; past
/// either, it forgets them all and learns them again from the next answers.
pub const MAX_LEADER_HINTS: usize = 256;

/// Most methods of one app a transport sends to its leader; past it, it forgets them and learns
/// them again.
pub const MAX_FOLLOWED_METHODS: usize = 64;

/// Every this many calls of an app, a call goes the way that measured slower, so both
/// measurements stay current as the network changes.
pub const PROBE_EVERY: u64 = 16;

/// The weight of a call's latency in its way's moving average.
const LATENCY_WEIGHT: f64 = 0.2;

/// A node's base URL as a hint names it: `http` or `https`, ending in `/`.
fn node_url(named: &str) -> Option<Url> {
    let url = if named.ends_with('/') {
        Url::parse(named)
    } else {
        Url::parse(&format!("{named}/"))
    }
    .ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// Where one app's calls go: its leader, or the node the transport connected to (which
/// forwards them), whichever answered faster lately
/// ([Clients are sent to the leader](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-the-leader)).
#[derive(Debug)]
pub(crate) struct Route {
    leader: Url,
    /// The methods a node answered with [`LEADER_HEADER`]: calls, never views.
    methods: std::collections::HashSet<String>,
    /// Moving averages of a call's latency, in milliseconds: through the node connected to,
    /// and to the leader.
    here_ms: Option<f64>,
    leader_ms: Option<f64>,
    /// Whether the leader's first call, which opens its channel (attestation, handshake), was
    /// left out of `leader_ms`.
    warm: bool,
    sent: u64,
}

impl Route {
    pub(crate) fn new(leader: Url) -> Self {
        Self {
            leader,
            methods: std::collections::HashSet::new(),
            here_ms: None,
            leader_ms: None,
            warm: false,
            sent: 0,
        }
    }

    /// Whether the next call goes to the leader: until the leader has a measurement, yes;
    /// then the way with the lower average, except every [`PROBE_EVERY`]th call, which takes
    /// the other.
    pub(crate) fn goes_to_leader(&mut self) -> bool {
        self.sent += 1;
        let probe = self.sent.is_multiple_of(PROBE_EVERY);
        let leader_faster = match (self.leader_ms, self.here_ms) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(leader), Some(here)) => leader < here,
        };
        leader_faster != probe
    }

    /// Count a call that took `ms`, to the leader or through the node connected to.
    pub(crate) fn record(&mut self, to_leader: bool, ms: f64) {
        if to_leader && !self.warm {
            self.warm = true;
            return;
        }
        let average = if to_leader {
            &mut self.leader_ms
        } else {
            &mut self.here_ms
        };
        *average = Some(average.map_or(ms, |a| a + LATENCY_WEIGHT * (ms - a)));
    }
}

/// Told of the session each refresh opened ([`Transport::on_refresh`]).
type OnRefresh = Box<dyn Fn(&Session) + Send + Sync>;

/// The credential a transport's requests carry, shared with the channels it opens to the apps'
/// leaders, so a sign-in, a refresh or a `forget` holds for every node it talks to.
#[derive(Default)]
struct Held {
    auth: RwLock<Option<String>>,
    session: RwLock<Option<Session>>,
    /// A visitor through a public link, whose credential is signed fresh for each request.
    visitor: RwLock<Option<crate::visitor::Visitor>>,
    /// One refresh at a time: requests that got a `401` together refresh once
    /// (a refresh token presented twice ends the session).
    refreshing: tokio::sync::Mutex<()>,
    on_refresh: std::sync::OnceLock<OnRefresh>,
}

/// The leaders a transport learned ([`LEADER_HEADER`]): each app's route, and one channel per
/// leader node.
#[derive(Default)]
struct Leaders {
    routes: HashMap<String, Route>,
    /// The node holding each organization or app a relayed answer named
    /// ([`HOLDERS_HEADER`]), by [`Request::subject`].
    holders: HashMap<String, Url>,
    channels: HashMap<Url, Arc<Transport>>,
}

/// The sealed, attested channel to one node, with the credential its
/// requests carry.
pub struct Transport {
    base: Url,
    http: reqwest::Client,
    sealed: Arc<SealedTransport>,
    policy: Policy,
    held: Arc<Held>,
    /// Whether calls may go to the app's leader once a node named it ([`Self::follow_leaders`]).
    follow: AtomicBool,
    leaders: std::sync::Mutex<Leaders>,
}

impl Transport {
    /// The node at `base`, trusted only once `policy` accepts its attestation;
    /// each request may take 60 s.
    ///
    /// # Errors
    /// When `base` is not a URL or the HTTP client cannot be built.
    pub fn connect(base: &str, policy: Policy) -> eyre::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(crate::CONNECT_TIMEOUT)
            .timeout(std::time::Duration::from_secs(60))
            .build()?;
        Self::with_http(base, policy, http)
    }

    /// [`Self::connect`] over `http` (its timeouts, its proxy settings).
    ///
    /// # Errors
    /// When `base` is not a URL.
    pub fn with_http(base: &str, policy: Policy, http: reqwest::Client) -> eyre::Result<Self> {
        let base: Url = if base.ends_with('/') {
            base.parse()?
        } else {
            format!("{base}/").parse()?
        };
        Ok(Self::attested(base, policy, http, Arc::default()))
    }

    /// The channel to the node at `base`, attested under `policy`, carrying `held`'s credential.
    fn attested(base: Url, policy: Policy, http: reqwest::Client, held: Arc<Held>) -> Self {
        let sealed = Arc::new(SealedTransport::attested(
            base.clone(),
            http.clone(),
            Arc::new(HttpAttestor {
                policy: policy.clone(),
                seen_release: Arc::default(),
            }),
        ));
        Self {
            base,
            http,
            sealed,
            policy,
            held,
            follow: AtomicBool::new(false),
            leaders: std::sync::Mutex::default(),
        }
    }

    /// Send an app's calls to its leader, once a node named it ([`LEADER_HEADER`]), when that
    /// answers faster than through this transport's node, which forwards them (`Route`):
    /// a client near the leader skips the forward, one far from it keeps its nearby node.
    /// The leader is attested under this transport's policy first, as any node is. A leader
    /// that cannot be reached or answers `421` is forgotten, and the call goes to this
    /// transport's node. Views always go to this transport's node. Off by default.
    pub fn follow_leaders(&self, follow: bool) {
        self.follow.store(follow, Ordering::Relaxed);
        if !follow {
            self.leaders().routes.clear();
        }
    }

    /// A transport over a sealed channel made elsewhere (a test's, sealed to
    /// a known key).
    #[cfg(test)]
    pub(crate) fn from_parts(
        base: Url,
        http: reqwest::Client,
        sealed: Arc<SealedTransport>,
    ) -> Self {
        Self {
            base,
            http,
            sealed,
            policy: Policy::default(),
            held: Arc::default(),
            follow: AtomicBool::new(false),
            leaders: std::sync::Mutex::default(),
        }
    }

    /// The node's base URL (ends in `/`).
    #[must_use]
    pub fn base(&self) -> &Url {
        &self.base
    }

    /// The unsealed HTTP client, for the one route served in the clear
    /// (`/attestation`).
    #[must_use]
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Attest the node and open the sealed session now, so a node whose quote
    /// the policy refuses is found before any request.
    ///
    /// # Errors
    /// When the node cannot be attested, or refuses the handshake.
    pub async fn attest(&self) -> Result<()> {
        self.sealed.connect().await.map_err(Error::Transport)
    }

    /// Use an API key for every request.
    pub async fn use_api_key(&self, key: &str) {
        *self.held.visitor.write().await = None;
        *self.held.auth.write().await = Some(key.to_owned());
    }

    /// Call as `visitor` through its public link: each request signs a fresh credential.
    pub async fn use_visitor(&self, visitor: crate::visitor::Visitor) {
        *self.held.auth.write().await = None;
        *self.held.session.write().await = None;
        *self.held.visitor.write().await = Some(visitor);
    }

    /// Carry no credential: drop the API key, the session and the visitor.
    pub async fn forget(&self) {
        *self.held.visitor.write().await = None;
        *self.held.auth.write().await = None;
        *self.held.session.write().await = None;
    }

    /// Use a session token for every request, refreshed on a `401`.
    pub async fn use_session(&self, session: Session) {
        *self.held.visitor.write().await = None;
        *self.held.auth.write().await = Some(session.session_token.clone());
        *self.held.session.write().await = Some(session);
    }

    /// The session held now (a refresh replaces it).
    pub async fn session(&self) -> Option<Session> {
        self.held.session.read().await.clone()
    }

    /// Hand each session a refresh opens to `kept`, before anything else is sent with it: the
    /// refresh may have spent the token before, so whoever stores the session stores this one.
    /// Set once; a later one is ignored.
    pub fn on_refresh(&self, kept: impl Fn(&Session) + Send + Sync + 'static) {
        let _set = self.held.on_refresh.set(Box::new(kept));
    }

    /// Send `req` and answer the node's response, whatever its status. With
    /// [`Credential::Held`], a `401` to a session this transport can refresh
    /// (it holds the refresh token) is refreshed once, on this node, and the
    /// request sent once more: the node that issued the session may be gone,
    /// or have been removed, and a refresh works on any node. A request whose
    /// body carries a passkey's approval (`confirm`) is never sent again: the
    /// node spent its single-use challenge on the first send, so its `401` (an
    /// assertion the node refused) is the answer.
    ///
    /// # Errors
    /// When the node cannot be reached or attested, or its answer not opened
    /// ([`Error::Transport`]); a sealed envelope it refuses as too large is
    /// [`Error::Api`] `413 TOO_LARGE`.
    pub async fn send(&self, req: Request) -> Result<reqwest::Response> {
        let call = if self.follow.load(Ordering::Relaxed) {
            req.leader_call()
                .map(|(app, method)| (app.to_owned(), method.to_owned()))
        } else {
            None
        };
        let Some((app, method)) = call else {
            return self.send_hinted(req).await;
        };
        if let Some(leader) = self.leader_for(&app, &method) {
            let started = std::time::Instant::now();
            match leader.send_here(req.clone()).await {
                Ok(resp) if resp.status().as_u16() != 421 => {
                    self.timed(&app, true, started);
                    self.learn_leader(&app, &method, &resp);
                    return Ok(resp);
                }
                Ok(resp) => {
                    self.forget_leader(&app);
                    if !req.resendable() {
                        return Ok(resp);
                    }
                }
                Err(e) => {
                    self.forget_leader(&app);
                    if !req.resendable() {
                        return Err(e);
                    }
                }
            }
        }
        let started = std::time::Instant::now();
        let resp = self.send_hinted(req).await?;
        self.learn_leader(&app, &method, &resp);
        if resp.status().is_success() {
            self.timed(&app, false, started);
        }
        Ok(resp)
    }

    /// [`Self::send`] to a node holding what `req` names when a relay named one, else to this
    /// transport's node; learns the holders an answer names. A request about an organization
    /// or app (`orgs/{org}/…`, `apps/{app}/…`, a `POST apps` naming its `org`) goes to the
    /// holder: a relay is always one hop more. The holder is attested under this transport's
    /// policy first, as any node is. One that cannot be reached or answers `421` is forgotten,
    /// and the request goes to this transport's node when sending it twice is safe (a read, or
    /// a call with its idempotency key and no passkey's approval). A holder that has since lost
    /// its copy relays the request itself and names the holders anew.
    async fn send_hinted(&self, req: Request) -> Result<reqwest::Response> {
        let Some(subject) = req.subject() else {
            return self.send_here(req).await;
        };
        if let Some(holder) = self.holder_for(&subject) {
            match holder.send_here(req.clone()).await {
                Ok(resp) if resp.status().as_u16() != 421 => {
                    self.learn_holders(&subject, &resp);
                    return Ok(resp);
                }
                Ok(resp) => {
                    self.forget_holder(&subject);
                    if !req.safe_to_resend() {
                        return Ok(resp);
                    }
                }
                Err(e) => {
                    self.forget_holder(&subject);
                    if !req.safe_to_resend() {
                        return Err(e);
                    }
                }
            }
        }
        let resp = self.send_here(req).await?;
        self.learn_holders(&subject, &resp);
        Ok(resp)
    }

    /// The channel to the node holding `subject`, when one is known.
    fn holder_for(&self, subject: &str) -> Option<Arc<Transport>> {
        let leaders = self.leaders();
        let url = leaders.holders.get(subject)?;
        leaders.channels.get(url).cloned()
    }

    /// Remember the first holder `resp` names for `subject` ([`HOLDERS_HEADER`]), opening a
    /// channel to it that shares this transport's credential; one naming this transport's node
    /// forgets it. An answer that names none leaves what is known.
    fn learn_holders(&self, subject: &str, resp: &reqwest::Response) {
        let Some(url) = resp
            .headers()
            .get(HOLDERS_HEADER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').find_map(|u| node_url(u.trim())))
        else {
            return;
        };
        if url == self.base {
            self.forget_holder(subject);
            return;
        }
        let mut leaders = self.leaders();
        if leaders.holders.len() >= MAX_HOLDER_HINTS && !leaders.holders.contains_key(subject)
            || leaders.channels.len() >= MAX_LEADER_HINTS && !leaders.channels.contains_key(&url)
        {
            *leaders = Leaders::default();
        }
        if !leaders.channels.contains_key(&url) {
            let channel = Self::attested(
                url.clone(),
                self.policy.clone(),
                self.http.clone(),
                Arc::clone(&self.held),
            );
            let _prev = leaders.channels.insert(url.clone(), Arc::new(channel));
        }
        let _prev = leaders.holders.insert(subject.to_owned(), url);
    }

    /// Send requests about `subject` to this transport's node again, until a relay names its
    /// holders anew.
    fn forget_holder(&self, subject: &str) {
        let _gone = self.leaders().holders.remove(subject);
    }

    /// The channel to `app`'s leader when `method`'s next call goes there ([`Route::goes_to_leader`]).
    fn leader_for(&self, app: &str, method: &str) -> Option<Arc<Transport>> {
        let mut leaders = self.leaders();
        let route = leaders.routes.get_mut(app)?;
        if !route.methods.contains(method) || !route.goes_to_leader() {
            return None;
        }
        let url = route.leader.clone();
        leaders.channels.get(&url).cloned()
    }

    /// Count a call of `app` begun at `started`, to its leader or through this node.
    fn timed(&self, app: &str, to_leader: bool, started: std::time::Instant) {
        let ms = started.elapsed().as_secs_f64() * 1e3;
        if let Some(route) = self.leaders().routes.get_mut(app) {
            route.record(to_leader, ms);
        }
    }

    /// Remember the leader `resp` names for `app` and that `method` is a call worth sending
    /// there ([`LEADER_HEADER`]), opening a channel to it that shares this transport's
    /// credential; another leader than known starts its measurements again, and one naming
    /// this transport's node forgets the app. An answer that names none leaves what is known.
    fn learn_leader(&self, app: &str, method: &str, resp: &reqwest::Response) {
        let Some(named) = resp
            .headers()
            .get(LEADER_HEADER)
            .and_then(|v| v.to_str().ok())
        else {
            return;
        };
        let Some(url) = node_url(named) else { return };
        if url == self.base {
            self.forget_leader(app);
            return;
        }
        let mut leaders = self.leaders();
        if leaders.routes.len() >= MAX_LEADER_HINTS && !leaders.routes.contains_key(app)
            || leaders.channels.len() >= MAX_LEADER_HINTS && !leaders.channels.contains_key(&url)
        {
            *leaders = Leaders::default();
        }
        if !leaders.channels.contains_key(&url) {
            let channel = Self::attested(
                url.clone(),
                self.policy.clone(),
                self.http.clone(),
                Arc::clone(&self.held),
            );
            let _prev = leaders.channels.insert(url.clone(), Arc::new(channel));
        }
        let route = leaders
            .routes
            .entry(app.to_owned())
            .or_insert_with(|| Route::new(url.clone()));
        if route.leader != url {
            *route = Route::new(url);
        }
        if route.methods.len() >= MAX_FOLLOWED_METHODS && !route.methods.contains(method) {
            route.methods.clear();
        }
        let _new = route.methods.insert(method.to_owned());
    }

    /// Send `app`'s calls to this transport's node again, until a node names its leader anew.
    fn forget_leader(&self, app: &str) {
        let _gone = self.leaders().routes.remove(app);
    }

    fn leaders(&self) -> std::sync::MutexGuard<'_, Leaders> {
        self.leaders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// [`Self::send`] to this transport's node, whatever leader it knows.
    async fn send_here(&self, req: Request) -> Result<reqwest::Response> {
        let held = matches!(req.credential, Credential::Held);
        let visitor = self.held.visitor.read().await.clone();
        let token = match (held, visitor) {
            (true, Some(v)) => Some(
                v.bearer(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs()),
                ),
            ),
            (true, None) => self.held.auth.read().await.clone(),
            (false, _) => None,
        };
        let resp = self.send_once(&req, token.as_deref()).await?;
        if !held
            || resp.status().as_u16() != 401
            || req.relative_path() == REFRESH_PATH
            || req.carries_confirm()
        {
            return Ok(resp);
        }
        let Some(sent) = token else { return Ok(resp) };
        match self.refreshed_after(&sent).await {
            Some(fresh) => self.send_once(&req, Some(&fresh)).await,
            None => Ok(resp),
        }
    }

    /// [`Self::send`]'s JSON answer, a refusal as its [`Error`].
    ///
    /// # Errors
    /// As [`Self::send`], and [`answer`].
    pub async fn json(&self, req: Request) -> Result<Value> {
        answer(self.send(req).await?).await
    }

    /// [`Self::json`], answering a `412 CONFIRM_REQUIRED` with `passkey`'s
    /// assertion over the node's challenge: the same JSON body again, with
    /// `confirm: { challengeId, assertion }`.
    ///
    /// # Errors
    /// As [`Self::json`].
    pub async fn confirmed(&self, req: Request, passkey: &mut dyn Passkey) -> Result<Value> {
        self.approved(req, Some(passkey), None).await
    }

    /// [`Self::json`], answering the two-round refusals a route may give
    /// first: a `412 CONFIRM_REQUIRED` with `passkey`'s assertion over the
    /// node's challenge (`confirm: { challengeId, assertion }`), and a `428
    /// OPERATOR_SIGNATURE_REQUIRED` with `operator`'s signature over the
    /// statement it names, under a nonce made here
    /// (`operatorProof: { nonce, signature }`), each into
    /// the same JSON body, sent again. Without the one a refusal asks for, the
    /// refusal is returned. Each is answered once: a challenge is single-use.
    ///
    /// # Errors
    /// As [`Self::json`].
    pub async fn approved(
        &self,
        req: Request,
        mut passkey: Option<&mut dyn Passkey>,
        operator: Option<&OperatorSigner<'_>>,
    ) -> Result<Value> {
        let mut req = req;
        let (mut confirmed, mut signed) = (false, false);
        loop {
            let e = match self.json(req.clone()).await {
                Err(e) => e,
                done => return done,
            };
            let details = e.details().cloned().unwrap_or(Value::Null);
            let (field, value) = match (e.code(), passkey.as_deref_mut(), operator) {
                (Some("CONFIRM_REQUIRED"), Some(pk), _) if !confirmed => {
                    confirmed = true;
                    ("confirm", confirmation(&details, pk)?)
                }
                (Some("OPERATOR_SIGNATURE_REQUIRED"), _, Some(sign)) if !signed => {
                    signed = true;
                    ("operatorProof", operator_proof(&details, sign)?)
                }
                _ => return Err(e),
            };
            let Body::Json(Value::Object(b)) = &mut req.body else {
                return Err(e);
            };
            let _prev = b.insert(field.into(), value);
            // A versioned decision names, beside its proof, the version the signed statement made.
            if let Some(version) = statement_version(&details).filter(|_| field == "operatorProof")
            {
                let _kept = b.entry("version").or_insert(version);
            }
        }
    }

    /// A server-sent event stream: `(id, event, data)` per frame, `data`
    /// parsed as JSON when it is.
    ///
    /// # Errors
    /// As [`Self::send`]; a refused stream is [`Error::Api`] `EVENTS`.
    pub async fn events(
        &self,
        req: Request,
    ) -> Result<impl Stream<Item = (String, String, Value)>> {
        let resp = self.send(req).await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            return Err(answer(resp).await.err().unwrap_or(Error::Api {
                status,
                code: "EVENTS".into(),
                message: "event stream refused".into(),
                details: Value::Null,
            }));
        }
        Ok(Box::pin(sse_frames(resp.bytes_stream())))
    }

    /// Swap the refresh token for a new session, on this node (any node of
    /// the cluster takes it).
    ///
    /// # Errors
    /// When no session is held, or the node refuses the refresh.
    pub async fn refresh(&self) -> Result<Session> {
        let current = self
            .session()
            .await
            .ok_or_else(|| eyre::eyre!("no session"))?;
        let token = self.held.auth.read().await.clone();
        let req = Request::new(Method::POST, REFRESH_PATH)
            .json(json!({ "refreshToken": current.refresh_token }));
        let resp = self.send_once(&req, token.as_deref()).await?;
        let s: Session = serde_json::from_value(answer(resp).await?).map_err(eyre::Report::from)?;
        if let Some(kept) = self.held.on_refresh.get() {
            kept(&s);
        }
        self.use_session(s.clone()).await;
        Ok(s)
    }

    /// The session token to send again after `sent` was answered `401`: one a
    /// concurrent request already refreshed into, else a refresh's. `None` when
    /// `sent` is not a session this transport can refresh (an API key, a
    /// session without its refresh token) or the refresh fails.
    async fn refreshed_after(&self, sent: &str) -> Option<String> {
        let _one = self.held.refreshing.lock().await;
        let session = self.held.session.read().await.clone()?;
        if session.session_token != sent {
            let current = self.held.auth.read().await.clone()?;
            return (current != sent && current == session.session_token).then_some(current);
        }
        if session.refresh_token.is_empty() {
            return None;
        }
        self.refresh().await.ok().map(|s| s.session_token)
    }

    async fn send_once(&self, req: &Request, token: Option<&str>) -> Result<reqwest::Response> {
        let mut url = self
            .base
            .join(req.relative_path())
            .map_err(eyre::Report::from)?;
        if !req.query.is_empty() {
            let _pairs = url.query_pairs_mut().extend_pairs(&req.query);
        }
        let mut builder = self
            .http
            .request(req.method.clone(), url)
            .headers(req.headers.clone());
        match (&req.credential, token) {
            (Credential::Authorization(value), _) => {
                builder = builder.header(reqwest::header::AUTHORIZATION, value.clone());
            }
            (Credential::Held, Some(token)) => builder = builder.bearer_auth(token),
            _ => {}
        }
        builder = match &req.body {
            Body::Empty => builder,
            Body::Json(b) => builder.json(b),
            Body::Bytes {
                content_type,
                bytes,
            } => builder
                .header("content-type", &**content_type)
                .body(bytes.clone()),
        };
        let request = builder.build().map_err(eyre::Report::from)?;
        self.sealed.execute(request).await.map_err(sealed_error)
    }
}

/// Server-sent event frames from a response body: `(id, event, data)` each.
fn sse_frames<S>(bytes: S) -> impl Stream<Item = (String, String, Value)>
where
    S: Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin,
{
    futures_util::stream::unfold((bytes, String::new()), |(mut bytes, mut buf)| async move {
        loop {
            if let Some(pos) = buf.find("\n\n") {
                let frame: String = buf.drain(..pos + 2).collect();
                let (mut id, mut kind, mut data) = (String::new(), String::new(), String::new());
                for line in frame.lines() {
                    if let Some(v) = line.strip_prefix("id:") {
                        v.trim().clone_into(&mut id);
                    } else if let Some(v) = line.strip_prefix("event:") {
                        v.trim().clone_into(&mut kind);
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data.push_str(v.trim());
                    }
                }
                if kind.is_empty() && data.is_empty() {
                    continue;
                }
                let value = serde_json::from_str(&data).unwrap_or(Value::String(data));
                return Some(((id, kind, value), (bytes, buf)));
            }
            match bytes.next().await {
                Some(Ok(chunk)) => buf.push_str(&String::from_utf8_lossy(&chunk)),
                _ => return None,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use serde_json::json;

    use super::{api_error, node_url, sse_frames, Body, Credential, Request, Route, PROBE_EVERY};
    use crate::Error;
    use reqwest::Method;

    #[test]
    fn a_request_builds_what_a_route_layer_names() {
        let req = Request::new(Method::DELETE, "/orgs/o-1")
            .query("cascade", "true")
            .json(json!({ "reason": "x" }))
            .credential(Credential::Anonymous);
        assert_eq!(req.relative_path(), "orgs/o-1");
        assert_eq!(req.query, vec![("cascade".into(), "true".into())]);
        assert!(matches!(req.body, Body::Json(ref v) if v["reason"] == "x"));
        assert!(matches!(req.credential, Credential::Anonymous));
        let raw = Request::new(Method::POST, "packages").bytes("application/octet-stream", vec![1]);
        assert!(
            matches!(raw.body, Body::Bytes { ref content_type, ref bytes } if content_type == "application/octet-stream" && bytes.as_ref() == [1])
        );
    }

    /// Only calls may go to an app's leader; views and every other route stay on the node the
    /// client connected to. Only a call with its key, and no `confirm`, is sent twice.
    #[test]
    fn only_calls_follow_the_leader() {
        let post =
            |path: &str, body: serde_json::Value| Request::new(Method::POST, path).json(body);
        let call = post(
            "apps/a1/intents",
            json!({ "method": "set", "idempotencyKey": "k" }),
        );
        assert_eq!(call.leader_call(), Some(("a1", "set")));
        assert!(call.resendable());
        let keyless = post("/apps/a1/intents", json!({ "method": "set" }));
        assert_eq!(keyless.leader_call(), Some(("a1", "set")));
        assert!(!keyless.resendable());
        let confirmed = post(
            "apps/a1/intents",
            json!({ "method": "pay", "idempotencyKey": "k", "confirm": {} }),
        );
        assert!(!confirmed.resendable());
        let by_path = post("apps/a1/methods/set", json!({ "args": {} }));
        assert_eq!(by_path.leader_call(), Some(("a1", "set")));
        assert_eq!(
            post("apps/a1/views", json!({ "method": "get" })).leader_call(),
            None
        );
        assert_eq!(post("apps/a1/intents", json!({})).leader_call(), None);
        assert_eq!(post("apps/a1/files", json!({})).leader_call(), None);
        assert_eq!(post("apps/a1/methods/a/b", json!({})).leader_call(), None);
        assert_eq!(
            Request::new(Method::GET, "apps/a1/intents").leader_call(),
            None
        );
    }

    #[test]
    fn a_request_is_about_the_organization_or_app_its_route_or_body_names() {
        let get = |path: &str| Request::new(Method::GET, path);
        assert_eq!(get("orgs/o1").subject().as_deref(), Some("org:o1"));
        assert_eq!(
            get("/orgs/o1/members?x=1").subject().as_deref(),
            Some("org:o1")
        );
        assert_eq!(get("apps/a1/events").subject().as_deref(), Some("app:a1"));
        assert_eq!(get("orgs").subject(), None);
        assert_eq!(get("apps").subject(), None);
        assert_eq!(get("auth/me").subject(), None);
        let create = |body: serde_json::Value| Request::new(Method::POST, "apps").json(body);
        assert_eq!(
            create(json!({ "org": "o1", "name": "n" }))
                .subject()
                .as_deref(),
            Some("org:o1")
        );
        assert_eq!(create(json!({ "name": "n" })).subject(), None);
        assert!(get("orgs/o1").safe_to_resend());
        assert!(!Request::new(Method::POST, "orgs/o1/members")
            .json(json!({}))
            .safe_to_resend());
    }

    #[test]
    fn a_hint_names_a_node_by_its_base_url() {
        assert_eq!(
            node_url("https://n1.example").map(String::from),
            Some("https://n1.example/".to_owned())
        );
        assert_eq!(node_url("ftp://n1.example"), None);
        assert_eq!(node_url("not a url"), None);
    }

    fn route() -> Route {
        Route::new("http://leader.test/".parse().unwrap())
    }

    /// How many of `n` calls go to the leader.
    fn to_leader(r: &mut Route, n: u64) -> u64 {
        (0..n).map(|_| u64::from(r.goes_to_leader())).sum()
    }

    /// A route tries the leader until it has measured it, leaving out the call that opened
    /// the leader's channel.
    #[test]
    fn a_route_tries_the_leader_first_and_skips_its_opening_call() {
        let mut r = route();
        r.record(false, 10.0);
        assert!(r.goes_to_leader());
        r.record(true, 500.0);
        assert!(r.goes_to_leader(), "the opening call is not a measurement");
        assert_eq!(r.leader_ms, None);
        r.record(true, 4.0);
        assert_eq!(r.leader_ms, Some(4.0));
    }

    /// A client near the leader sends its calls there; one far from it keeps them on its own
    /// node. Each still probes the other way every `PROBE_EVERY` calls.
    #[test]
    fn a_route_takes_the_faster_way_and_probes_the_other() {
        let mut near = route();
        near.record(false, 10.0);
        near.record(true, 1.0);
        near.record(true, 4.0);
        assert_eq!(to_leader(&mut near, PROBE_EVERY * 4), PROBE_EVERY * 4 - 4);

        let mut far = route();
        far.record(false, 10.0);
        far.record(true, 1.0);
        far.record(true, 80.0);
        assert_eq!(to_leader(&mut far, PROBE_EVERY * 4), 4);
    }

    /// The measurements follow the network: a leader that grew slower loses the calls.
    #[test]
    fn a_route_moves_when_the_leader_slows() {
        let mut r = route();
        r.record(false, 10.0);
        r.record(true, 1.0);
        r.record(true, 4.0);
        assert!(r.goes_to_leader());
        for _ in 0..20 {
            r.record(true, 50.0);
        }
        assert!(!r.goes_to_leader());
    }

    #[test]
    fn a_refusal_maps_to_its_error() {
        let e = api_error(
            412,
            &json!({ "error": "CONFIRM_REQUIRED", "message": "m", "details": { "challengeId": "c" } }),
        );
        assert_eq!(e.code(), Some("CONFIRM_REQUIRED"));
        assert_eq!(e.details().unwrap()["challengeId"], "c");
        assert!(matches!(
            api_error(421, &json!({ "error": "WRONG_NODE" })),
            Error::WrongNode { .. }
        ));
    }

    /// A node released before the common error shape refuses with
    /// `{error: {code, message}}`; both are the same error.
    #[test]
    fn a_refusal_reads_the_same_from_either_envelope() {
        let new = json!({ "status": 412, "error": "CONFIRM_REQUIRED", "message": "m", "details": { "challengeId": "c" } });
        let old = json!({ "error": { "code": "CONFIRM_REQUIRED", "message": "m", "details": { "challengeId": "c" } } });
        for v in [new, old] {
            let e = api_error(412, &v);
            assert!(
                matches!(&e, Error::Api { status: 412, code, message, details }
                    if code == "CONFIRM_REQUIRED" && message == "m" && details["challengeId"] == "c"),
                "{v}"
            );
        }
        assert!(matches!(
            api_error(
                421,
                &json!({ "error": { "code": "WRONG_NODE", "message": "m" } })
            ),
            Error::WrongNode { .. }
        ));
    }

    /// A node that answers every request `401` but a refresh, and logs what it was sent.
    async fn refusing_node() -> (
        super::Transport,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        use std::sync::{Arc, Mutex};

        use axum::extract::State;
        use axum::http::{StatusCode, Uri};
        use axum::response::IntoResponse;
        use axum::Json;
        use calimero_sealed::{intercept, SealedOptions, SealedTransport as Server};

        type Log = Arc<Mutex<Vec<String>>>;
        async fn handle(State(log): State<Log>, uri: Uri) -> axum::response::Response {
            let path = uri.path().trim_start_matches('/').to_owned();
            log.lock().unwrap().push(path.clone());
            if path == super::REFRESH_PATH {
                let n = log.lock().unwrap().len();
                return Json(json!({
                    "accountId": "a",
                    "sessionToken": format!("s{n}"),
                    "expiresAt": 0,
                    "refreshToken": format!("r{n}"),
                }))
                .into_response();
            }
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "UNAUTHENTICATED", "message": "the assertion did not verify" })),
            )
                .into_response()
        }

        let log: Log = Arc::default();
        let server = Arc::new(Server::generate(&SealedOptions::default()));
        let router = axum::Router::new()
            .route("/{*rest}", axum::routing::any(handle))
            .with_state(Arc::clone(&log));
        let app = tower::Layer::layer(
            &axum::middleware::from_fn_with_state(Arc::clone(&server), intercept),
            router,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base: url::Url = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        drop(tokio::spawn(async move {
            axum::serve(
                listener,
                axum::ServiceExt::<axum::extract::Request>::into_make_service(app),
            )
            .await
            .unwrap();
        }));
        let http = reqwest::Client::new();
        let sealed = Arc::new(calimero_sealed::client::SealedTransport::with_key(
            base.clone(),
            http.clone(),
            server.public_key(),
        ));
        let t = super::Transport::from_parts(base, http, sealed);
        t.use_session(crate::Session {
            account_id: "a".into(),
            session_token: "s0".into(),
            expires_at: 0,
            refresh_token: "r0".into(),
        })
        .await;
        (t, log)
    }

    /// A `401` to a request that carries a passkey's approval (`confirm`) is the
    /// answer, not an expired session: its challenge is single-use, so sent again
    /// after a refresh it could only be `400 UNKNOWN_CHALLENGE`, and the real
    /// refusal would be lost with a refresh spent.
    #[tokio::test]
    async fn a_401_to_an_approved_request_is_not_refreshed_or_sent_again() {
        let (t, log) = refusing_node().await;
        let e = t
            .json(Request::new(Method::POST, "auth/apikeys").json(json!({
                "label": "k",
                "confirm": { "challengeId": "1.c", "assertion": {} },
            })))
            .await
            .unwrap_err();
        assert!(
            matches!(&e, Error::Api { status: 401, message, .. } if message == "the assertion did not verify"),
            "{e}"
        );
        assert_eq!(*log.lock().unwrap(), ["auth/apikeys"]);
        assert_eq!(t.session().await.unwrap().session_token, "s0");

        // Without `confirm`, the same `401` is an expired session: refreshed, sent again.
        let (told, sent) = (std::sync::Arc::default(), std::sync::Arc::clone(&log));
        let kept: std::sync::Arc<std::sync::Mutex<Vec<_>>> = std::sync::Arc::clone(&told);
        t.on_refresh(move |s| {
            let sent = sent.lock().unwrap().len();
            kept.lock().unwrap().push((s.refresh_token.clone(), sent));
        });
        let _e = t
            .json(Request::new(Method::POST, "auth/apikeys").json(json!({ "label": "k" })))
            .await
            .unwrap_err();
        assert_eq!(
            *log.lock().unwrap(),
            [
                "auth/apikeys",
                "auth/apikeys",
                "auth/refresh",
                "auth/apikeys"
            ]
        );
        // The new session was handed out before the request was sent again.
        assert_eq!(*told.lock().unwrap(), [("r3".to_owned(), 3)]);
    }

    /// The operator's signature is over the statement the node states, under a nonce of this
    /// client's own: it expires a day from this clock, whatever expiry the node's nonce names.
    #[test]
    fn an_operator_statement_is_signed_under_a_nonce_of_the_clients_own() {
        use calimero_node::proof::Statement;
        let args = json!({ "org": "o", "replicas": [1, 2] });
        let named = Statement::for_operator("app", "__set_replicas", &args, u64::MAX);
        let details = json!({
            "subject": named.subject, "method": named.method, "args": named.args,
            "nonce": named.nonce, "cluster": "c", "message": "AAEC",
        });
        let now = calimero_node::types::now_secs();
        let proof = super::operator_proof(&details, &<[u8]>::to_vec).unwrap();
        let signed = Statement {
            nonce: proof["nonce"].as_str().unwrap().to_owned(),
            ..named
        };
        assert_eq!(
            proof["signature"],
            hex::encode(signed.operator_message("c"))
        );
        let day = calimero_node::proof::OPERATOR_STATEMENT_SECS;
        let expires = signed.expires_at().unwrap();
        assert!((now + day..=now + day + 5).contains(&expires), "{expires}");

        for part in ["cluster", "subject", "method", "args"] {
            let mut without = details.clone();
            let _gone = without.as_object_mut().unwrap().remove(part);
            let _said = super::operator_proof(&without, &<[u8]>::to_vec).expect_err(part);
        }
    }

    #[tokio::test]
    async fn server_sent_events_decode_across_chunks() {
        let chunks: Vec<reqwest::Result<bytes::Bytes>> = vec![
            Ok("id: 1\nevent: committed\nda".into()),
            Ok("ta: {\"index\":1}\n\n: keep-alive\n\nevent: note\ndata: plain\n\n".into()),
        ];
        let frames: Vec<_> = sse_frames(futures_util::stream::iter(chunks))
            .collect()
            .await;
        assert_eq!(
            frames,
            vec![
                ("1".into(), "committed".into(), json!({ "index": 1 })),
                (String::new(), "note".into(), json!("plain")),
            ]
        );
    }
}
