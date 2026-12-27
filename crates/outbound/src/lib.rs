//! Outbound HTTPS requests from a run, and the secrets they may carry.
//!
//! A component's action asks the node for an HTTP request; the node hands the
//! request's bytes to the [`OutboundHost`] this crate makes for the run
//! ([`OutboundService::for_run`]). It makes a request only when every gate holds:
//!
//! 1. **The operator turned it on** (`[outbound] enabled`, off by
//!    default) and allows the request's host (`hosts`: listed, or `"*"` for
//!    any host an app declares).
//! 2. **The app declared a prefix covering the URL** in its signed bundle
//!    manifest (`outbound`): same host, and a path at or below the prefix's
//!    at a `/`. A run gets a client only when its app declares one.
//! 3. **Egress is on for the app**: neither its organization nor the instance
//!    turned it off. The node asks before every request ([`egress_gated`]), so
//!    a switch turned off reaches a run already going; while it is off every
//!    request is refused with [`EGRESS_OFF`], whatever the manifest declares
//!    and whatever was approved.
//! 4. **The run writes on this node** (a call, a follow-up, a timer, a
//!    delivery) or is a component's action: never a view, `init`, a migration
//!    or a compute run. The node and its component host decide that.
//! 5. **The request fits**: `https` on port 443 to a DNS name that resolves
//!    only to public addresses, no fragment, the size limits in
//!    `calimero_primitives::outbound`, no redirect followed. How many one run
//!    may send is the component host's bound (`MAX_HTTP_REQUESTS`).
//!
//! # Secrets
//!
//! An app never places, names or reads a secret in a request. Its signed
//! manifest binds each credential it needs to one host, path prefixes there
//! (`/v1/charges`, matched on whole segments; `/` for the whole host) and one
//! place ([`calimero_bundle::BundleSecret`]): a header (`authorization`, written
//! as `Bearer {}`) or a top-level field of a form-urlencoded or JSON body
//! (Turnstile's `secret`). On every request a run sends to that host under one of
//! those paths, the node attaches the value there itself (a request to another
//! path of the host carries none) ([`OutboundService::prepare`]), and refuses a
//! request that sets that header or field, or that still writes the retired
//! placeholder `{{secret:NAME}}` anywhere. So the app cannot put a key where an
//! honest upstream reads it as content and answers it back (a prompt asking for
//! the key reversed, an "invalid value: ..." error): the reflection trick no
//! redaction can follow through an arbitrary transform.
//!
//! The value is, in order: the instance owner's or its deployment managers'
//! ([`AppIdentity::own`]), else the operator's [`SecretProvider`]'s for `NAME`
//! **for the app the run belongs to**, identified by the node (package and
//! signer of the installed application), never by the guest, and only where the
//! operator's binding names the host too. As a second line, any copy of a value
//! in the response, as sent or in a common encoding (the `redact` module), is
//! replaced with `[redacted]` before the guest sees it. A failure reaches the
//! guest and the log only as its [`FailureKind`], never in the transport's
//! words. The guest never reads a secret, so it cannot write one into state,
//! where it would replicate to every member. What a key can do at the host it is
//! bound to is still the app's to use: bind least-privilege keys.
//!
//! Two providers: [`EnvSecrets`], the operator's own (environment variables
//! named in the node config, each scoped to app packages and hosts), and
//! [`SidecarSecrets`], a loopback endpoint the node asks. The sidecar is the
//! seam for a managed deployment: a secrets service next to the node (inside
//! the same TEE, say) answers for the secrets a deployer set for their app,
//! for every organization that runs it.
//!
//! Spec: [Outbound HTTPS](https://calimero-network.github.io/core/protocol/execution/#outbound-https),
//! [Secrets](https://calimero-network.github.io/core/protocol/secrets/),
//! [Call an external service](https://calimero-network.github.io/core/build/guides/outbound/).
//! Crate guide: [`crates/outbound/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/outbound/AGENTS.md).

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use borsh::BorshDeserialize;
use calimero_bundle::{is_forbidden_header, BundleSecret, SecretPlacement, SECRET_FORMAT_SLOT};
use calimero_primitives::outbound::{
    OutboundMethod, OutboundRequest, OutboundResponse, MAX_HEADERS, MAX_HEADER_BYTES,
    MAX_REQUEST_BODY, MAX_RESPONSE_BODY, MAX_URL, SECRETS_DOCS, SECRET_PLACEHOLDER, STREAM_HEADER,
    STREAM_SSE, TIMEOUT_MS,
};
use eyre::{bail, eyre, Result as EyreResult};

pub use calimero_bundle::{merge_approval, Approval, MAX_OUTBOUND_APPROVALS};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use zeroize::Zeroizing;

mod audit;
mod event_stream;
mod redact;
mod settings;

pub use audit::*;
pub use event_stream::{read_event_stream, MAX_STREAM_EVENT};
use event_stream::{BadStream, Streamed};
use redact::Redactor;
pub use redact::{
    MAX_ENCODED_SECRET_BYTES, MAX_REDACTION_PATTERNS, MAX_SECRETS_PER_REQUEST,
    MIN_ENCODED_SECRET_BYTES, PATTERNS_PER_SECRET,
};
pub use settings::*;

/// Sends a run's outbound request: borsh `OutboundRequest` in, borsh
/// `OutboundResponse` out (`calimero_primitives::outbound`).
pub trait OutboundHost: Send + Sync + fmt::Debug {
    /// Send `request`, or say why not.
    ///
    /// # Errors
    /// A message for the guest: a refused or malformed request, a failed
    /// connection, a timeout, a response over the size limit.
    fn send(&self, request: &[u8]) -> Result<Vec<u8>, String>;
}

/// The body bytes a run's outbound requests carried, for the node's per-app byte
/// counters: what the node handed the transport (the body as sent, credentials
/// attached), by the class of the host's answer, and what the host answered (the
/// body as received, before redaction). A refused or malformed request left
/// nothing and counts nothing. Headers are not counted, on either side.
///
/// It counts apart from the outbound audit (`audit.rs`), whose ring it leaves as
/// it is.
#[derive(Debug, Default)]
pub struct OutboundBytes {
    /// Bytes sent, by the answer's class: `2xx`, `3xx`, `4xx`, `5xx`, and no
    /// answer (no status came: the connection or the timeout failed it first). A
    /// streamed answer whose body failed after its status counts by that status.
    sent: [AtomicU64; 5],
    received: AtomicU64,
}

impl OutboundBytes {
    /// Bytes sent whose host answered, by the answer's class: `2xx` (and any
    /// status below 300), `3xx`, `4xx`, `5xx` (and any status above 599).
    #[must_use]
    pub fn sent_answered(&self) -> [u64; 4] {
        [0, 1, 2, 3].map(|i| self.sent[i].load(Ordering::Relaxed))
    }

    /// Bytes handed to the transport whose host never answered: they may or may
    /// not have left the node.
    #[must_use]
    pub fn sent_unanswered(&self) -> u64 {
        self.sent[4].load(Ordering::Relaxed)
    }

    /// Body bytes the hosts answered, before redaction: a streamed body that
    /// failed part-way counts what was read of it.
    #[must_use]
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    fn add_sent(&self, answer: Option<u16>, bytes: usize) {
        let class = match answer {
            Some(0..=299) => 0,
            Some(300..=399) => 1,
            Some(400..=499) => 2,
            Some(_) => 3,
            None => 4,
        };
        let _before = self.sent[class].fetch_add(bytes as u64, Ordering::Relaxed);
    }

    fn add_received(&self, bytes: usize) {
        let _before = self.received.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// The start of the refusal of a request that still writes `{{secret:NAME}}`.
/// Stable: a developer searching for it finds the guide.
pub const PLACEHOLDER_REFUSED: &str = "a request no longer names a secret as {{secret:NAME}}";

/// The app a run belongs to, as this node installed it. Never from the guest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppIdentity {
    /// The bundle's package, e.g. `com.calimero.mero-forms`.
    pub package: String,
    /// The bundle signer's `did:key`.
    pub signer: String,
    /// The credentials the release binds (its signed manifest's `secrets`), by name: each
    /// attached by the node to every request to its host, in its header or body field.
    /// Empty for a release that binds none, whose requests carry no secret.
    pub secrets: BTreeMap<String, BundleSecret>,
    /// Values set for bound names in merod: the instance owner's own (`PUT
    /// /apps/{app}/secrets/{name}`), else its deployment managers' (`PUT
    /// /deployments/{id}/secrets/{name}`). One wins over the operator's for its name, and
    /// goes only where its binding says. Empty for a release that binds none.
    pub own: OwnSecrets,
    /// The cluster operator's values for bound names, set in the system state and granted
    /// to this instance: after `own`, ahead of this node's [`SecretProvider`], and held to
    /// their hosts as its values are.
    pub operator: BTreeMap<String, Secret>,
}

/// The secret values an instance's owner or its deployment's managers set, by name. Its
/// `Debug` names them, never a value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct OwnSecrets(pub BTreeMap<String, Zeroizing<String>>);

impl fmt::Debug for OwnSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

/// The start of every refusal for a prefix the approver has not approved.
/// Stable: an app matches on it to tell a member to ask an admin.
pub const NOT_APPROVED: &str = calimero_primitives::outbound::OutboundRefusal::NotApproved.word();

/// The start of every refusal for a prefix the approver has never been asked
/// about, because a later version of the app declared it. Stable: an app
/// matches on it to show an admin what to approve.
pub const AWAITING_APPROVAL: &str =
    calimero_primitives::outbound::OutboundRefusal::AwaitingApproval.word();

/// The start of every refusal while the app's organization, or the instance,
/// turned egress off. Stable: an app matches on it to tell its user why
/// nothing can leave the cluster.
pub const EGRESS_OFF: &str = calimero_primitives::outbound::OutboundRefusal::EgressOff.word();

/// The refusal while the node cannot see which organization the app is in. It names no
/// [`OutboundRefusal`](calimero_primitives::outbound::OutboundRefusal): nobody has to act, and
/// the app may send the request again.
pub const APP_UNPLACED: &str =
    "this node cannot see yet which organization the app moved to: send the request again shortly";

/// Why no request leaves the cluster for one app right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoEgress {
    /// Turned off, by "its organization" or "the instance": [`EGRESS_OFF`].
    Off(&'static str),
    /// [`APP_UNPLACED`].
    Unplaced,
}

/// Whether egress is closed for one app right now, and why. The node answers it
/// from its replicated system state.
pub type EgressCheck = Arc<dyn Fn() -> Option<NoEgress> + Send + Sync>;

/// What the app's approver approves now, asked before each request of a run.
pub type ApprovalCheck = Arc<dyn Fn() -> Option<Approval> + Send + Sync>;

/// `inner`, asking `off` before each request and refusing it while egress is
/// closed ([`NoEgress`]), before any other gate: nothing is
/// resolved, filled in or sent. A refused request is recorded in `audit` under
/// `context` ([`AuditFailure::EgressOff`], or `Refused` for an unplaced app), as
/// `inner` records what it handles.
#[must_use]
pub fn egress_gated(
    inner: Arc<dyn OutboundHost>,
    off: EgressCheck,
    audit: Arc<OutboundAudit>,
    context: String,
) -> Arc<dyn OutboundHost> {
    Arc::new(EgressGated {
        inner,
        off,
        audit,
        context,
    })
}

/// [`egress_gated`]'s host.
struct EgressGated {
    inner: Arc<dyn OutboundHost>,
    off: EgressCheck,
    audit: Arc<OutboundAudit>,
    context: String,
}

impl fmt::Debug for EgressGated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EgressGated")
            .field("inner", &self.inner)
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}

impl OutboundHost for EgressGated {
    fn send(&self, request: &[u8]) -> Result<Vec<u8>, String> {
        if let Some(why) = (self.off)() {
            let at = audit::now_ms();
            let mut entry = OutboundRequest::try_from_slice(request)
                .map_or_else(|_| AuditEntry::malformed(at), |r| AuditEntry::of(&r, at));
            let (failure, reason) = match why {
                NoEgress::Off(who) => (
                    AuditFailure::EgressOff,
                    format!(
                        "{EGRESS_OFF}: {who} turned egress off, so no request leaves the cluster \
                         for this app, whatever was approved"
                    ),
                ),
                NoEgress::Unplaced => (AuditFailure::Refused, APP_UNPLACED.to_owned()),
            };
            entry.failure = Some(failure);
            self.audit.record(&self.context, entry);
            return Err(reason);
        }
        self.inner.send(request)
    }
}

/// A secret, and the hosts it may be sent to.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret {
    pub value: Zeroizing<String>,
    pub hosts: Vec<String>,
    /// What the node asks before attaching it and tells once a request carrying it is sent:
    /// the cluster operator's ceiling on it, for this run's grantees. `None`: no ceiling.
    pub meter: Option<SecretMeterRef>,
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secret")
            .field("value", &"…")
            .field("hosts", &self.hosts)
            .field("metered", &self.meter.is_some())
            .finish()
    }
}

/// The start of every refusal of a request that would carry a cluster operator's secret whose
/// monthly ceiling the instance, or its organization, reached: the secret is not attached and
/// the request is not sent. Stable: an app matches on it to tell its user to wait for the month
/// to turn.
pub const SECRET_LIMIT_REACHED: &str =
    calimero_primitives::outbound::OutboundRefusal::SecretLimitReached.word();

/// The cluster operator's ceiling on one of its secrets, as one run meets it: asked before the
/// secret is attached to a request, and told once a request carrying it went to the transport.
/// The node counts what it is told, so an app cannot keep a request from counting.
///
/// Spec: [The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)
pub trait SecretMeter: Send + Sync {
    /// Whether a request carrying the secret may go now.
    ///
    /// # Errors
    /// The limit reached (`100 requests a month for the instance`), worded for the app's
    /// developer: never the secret.
    fn admit(&self) -> Result<(), String>;

    /// A request carrying the secret was handed to the transport.
    fn sent(&self);
}

/// A shared [`SecretMeter`]: two are equal when they are the same one.
#[derive(Clone)]
pub struct SecretMeterRef(pub Arc<dyn SecretMeter>);

impl PartialEq for SecretMeterRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SecretMeterRef {}

impl fmt::Debug for SecretMeterRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretMeter")
    }
}

/// Where the node gets the operator's values of the secrets a release binds.
pub trait SecretProvider: Send + Sync + fmt::Debug {
    /// `name` for `app`, or `None` when there is none for that app.
    ///
    /// # Errors
    /// The provider could not be asked.
    fn secret(&self, app: &AppIdentity, name: &str) -> EyreResult<Option<Secret>>;
}

/// Secrets from environment variables the operator names in the node config.
#[derive(Debug)]
pub struct EnvSecrets {
    secrets: BTreeMap<String, EnvSecret>,
}

struct EnvSecret {
    value: Zeroizing<String>,
    packages: BTreeSet<String>,
    signers: BTreeSet<String>,
    hosts: Vec<String>,
}

/// Never the value: the service is `Debug`, and a log line must not carry a
/// secret.
impl fmt::Debug for EnvSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvSecret")
            .field("value", &"[redacted]")
            .field("packages", &self.packages)
            .field("signers", &self.signers)
            .field("hosts", &self.hosts)
            .finish()
    }
}

impl EnvSecrets {
    /// Reads every configured variable now, so a missing one fails the node's
    /// start rather than a request.
    ///
    /// # Errors
    /// A variable is unset or empty, or a secret names no package, no signer
    /// or no host.
    pub fn from_settings(settings: &OutboundSettings) -> EyreResult<Self> {
        let mut secrets = BTreeMap::new();
        for (name, entry) in &settings.env_secrets {
            if !is_secret_name(name) {
                bail!("outbound secret name {name:?} must be A-Z, 0-9 and _");
            }
            if entry.packages.is_empty() || entry.signers.is_empty() || entry.hosts.is_empty() {
                bail!("outbound secret {name} must name the app packages, their signers and the hosts it is for");
            }
            let value = std::env::var(&entry.env)
                .ok()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    eyre!(
                        "outbound secret {name}: environment variable {} is unset",
                        entry.env
                    )
                })?;
            let _ = secrets.insert(
                name.clone(),
                EnvSecret {
                    value: Zeroizing::new(value),
                    packages: entry.packages.iter().cloned().collect(),
                    signers: entry.signers.iter().cloned().collect(),
                    hosts: normalize_hosts(&entry.hosts)?,
                },
            );
        }
        Ok(Self { secrets })
    }
}

impl SecretProvider for EnvSecrets {
    fn secret(&self, app: &AppIdentity, name: &str) -> EyreResult<Option<Secret>> {
        Ok(self
            .secrets
            .get(name)
            .filter(|s| s.packages.contains(&app.package) && s.signers.contains(&app.signer))
            .map(|s| Secret {
                value: s.value.clone(),
                hosts: s.hosts.clone(),
                meter: None,
            }))
    }
}

/// Secrets from a loopback service next to the node.
///
/// The node `POST`s `{"package", "signer", "name"}` to `url` with
/// `Authorization: Bearer <token>`, and expects `200 {"value", "hosts"}` or
/// `404`. The service decides which secrets an app gets; the node still binds
/// each to the hosts the answer names, and to its own host list.
pub struct SidecarSecrets {
    url: reqwest::Url,
    token: Zeroizing<String>,
}

impl fmt::Debug for SidecarSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SidecarSecrets")
            .field("url", &self.url.as_str())
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct SidecarAsk<'a> {
    package: &'a str,
    signer: &'a str,
    name: &'a str,
}

#[derive(Deserialize)]
struct SidecarAnswer {
    value: String,
    hosts: Vec<String>,
}

impl SidecarSecrets {
    /// # Errors
    /// The URL is not `http` on a loopback address, or the token variable is unset.
    pub fn new(url: &str, token_env: &str) -> EyreResult<Self> {
        let url = reqwest::Url::parse(url)?;
        let loopback = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(d)) => d == "localhost",
            None => false,
        };
        if url.scheme() != "http" || !loopback {
            bail!("the outbound secrets sidecar must be http on a loopback address, got {url}");
        }
        let token = std::env::var(token_env)
            .ok()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                eyre!("outbound secrets sidecar: environment variable {token_env} is unset")
            })?;
        Ok(Self {
            url,
            token: Zeroizing::new(token),
        })
    }
}

impl SecretProvider for SidecarSecrets {
    fn secret(&self, app: &AppIdentity, name: &str) -> EyreResult<Option<Secret>> {
        let ask = serde_json::to_vec(&SidecarAsk {
            package: &app.package,
            signer: &app.signer,
            name,
        })?;
        let (status, body) = run_blocking(async {
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_millis(TIMEOUT_MS))
                .build()?;
            let response = client
                .post(self.url.clone())
                .bearer_auth(self.token.as_str())
                .header("content-type", "application/json")
                .body(ask)
                .send()
                .await?;
            let status = response.status().as_u16();
            let body = Zeroizing::new(read_capped(response, MAX_HEADER_BYTES * 8).await?);
            Ok::<_, eyre::Report>((status, body))
        })??;
        match status {
            200 => {
                let answer: SidecarAnswer = serde_json::from_slice(&body)?;
                Ok(Some(Secret {
                    value: Zeroizing::new(answer.value),
                    hosts: normalize_hosts(&answer.hosts)?,
                    meter: None,
                }))
            }
            404 => Ok(None),
            other => bail!("the outbound secrets sidecar answered {other}"),
        }
    }
}

/// A request that passed every check, with its secrets filled in.
pub struct Prepared {
    pub method: OutboundMethod,
    pub url: reqwest::Url,
    pub host: String,
    pub headers: Vec<(String, Zeroizing<String>)>,
    pub body: Zeroizing<Vec<u8>>,
    /// How long the transport waits for the whole exchange: the run's, else `TIMEOUT_MS`.
    pub timeout: Duration,
    /// The values of the credentials the node attached, once each.
    secrets: Vec<Zeroizing<String>>,
    /// The names of the credential bindings the node attached, in the order it
    /// attached them: what the audit lists, never a value.
    attached: Vec<String>,
    /// Their redaction from the response.
    redactor: Redactor,
    /// The app asked for its answer as an event stream ([`STREAM_HEADER`]).
    stream: bool,
    /// The JSON Pointer to a streamed event's text, which the attached bindings declare.
    text: Option<String>,
    /// The ceilings of the attached secrets that have one, told once it is sent.
    meters: Vec<SecretMeterRef>,
}

/// Header names and sizes only: the values and the body carry secrets.
impl fmt::Debug for Prepared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prepared")
            .field("method", &self.method)
            .field("url", &self.url.as_str())
            .field(
                "headers",
                &self.headers.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .field("body_len", &self.body.len())
            .field("timeout", &self.timeout)
            .field("secrets", &self.secrets.len())
            .field("stream", &self.stream)
            .finish()
    }
}

/// Sends a prepared request. Real HTTPS in production; a fake in tests.
pub trait Transport: Send + Sync + fmt::Debug {
    /// # Errors
    /// The request failed, timed out, or answered more than the limit.
    fn send(&self, request: &Prepared) -> EyreResult<(u16, Vec<u8>)>;

    /// [`Self::send`], handing the response to `sink` as it arrives.
    ///
    /// # Errors
    /// As [`Self::send`], or the sink's.
    fn send_streamed(
        &self,
        request: &Prepared,
        sink: &mut (dyn ResponseSink + Send),
    ) -> EyreResult<()> {
        let (status, body) = self.send(request)?;
        sink.head(status, false)?;
        sink.chunk(&body)
    }
}

/// Where a run's streamed answers go as the node reads them: the text at each binding's
/// declared pointer, redacted, in the pieces the redaction releases.
pub trait TextSink: Send + Sync + fmt::Debug {
    /// The next piece of text.
    fn text(&self, text: &str);
}

/// Where a streamed response goes as it arrives.
pub trait ResponseSink {
    /// The status, and whether the body is `text/event-stream`; before any chunk.
    ///
    /// # Errors
    /// The sink stops reading.
    fn head(&mut self, status: u16, event_stream: bool) -> EyreResult<()>;

    /// The next bytes of the body.
    ///
    /// # Errors
    /// The sink stops reading.
    fn chunk(&mut self, bytes: &[u8]) -> EyreResult<()>;
}

/// Cloudflare Turnstile's token check. The node posts a client's token here, through
/// the app's own outbound gate, before it runs a `captcha(turnstile)` method.
pub const TURNSTILE_VERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

/// The node's outbound policy: the operator's hosts and secrets.
#[derive(Debug)]
pub struct OutboundService {
    hosts: BTreeSet<String>,
    /// `hosts` held `"*"`: any host an app declares, still public-only.
    any_host: bool,
    secrets: Option<Arc<dyn SecretProvider>>,
    transport: Arc<dyn Transport>,
}

/// A credential could not be attached (a binding refused, a placeholder written, too
/// many secrets to redact): the refusal's kind in the audit ([`AuditFailure::Secret`]).
/// Its message is the reason the app reads.
#[derive(Debug)]
struct SecretRefused {
    reason: String,
    /// The credential binding refused, when one was (not for a placeholder or a
    /// redaction bound): the audit lists it.
    binding: Option<String>,
}

impl fmt::Display for SecretRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for SecretRefused {}

impl OutboundService {
    /// The service `[outbound]` describes, or `None` when it is off.
    ///
    /// # Errors
    /// A host is not a DNS name, a secret variable is unset, or the sidecar is
    /// not on a loopback address.
    pub fn from_settings(settings: &OutboundSettings) -> EyreResult<Option<Arc<Self>>> {
        if !settings.enabled {
            return Ok(None);
        }
        if settings.hosts.is_empty() {
            bail!("[outbound] is enabled but lists no hosts");
        }
        #[cfg_attr(not(feature = "outbound-testing"), allow(unused_mut))]
        let mut secrets: Option<Arc<dyn SecretProvider>> =
            match (&settings.sidecar, settings.env_secrets.is_empty()) {
                (Some(_), false) => {
                    bail!("[outbound] takes env_secrets or a sidecar, not both")
                }
                (Some(sidecar), true) => Some(Arc::new(SidecarSecrets::new(
                    &sidecar.url,
                    &sidecar.token_env,
                )?)),
                (None, false) => Some(Arc::new(EnvSecrets::from_settings(settings)?)),
                (None, true) => None,
            };
        let any_host = settings.hosts.iter().any(|h| h.trim() == "*");
        let named: Vec<String> = settings
            .hosts
            .iter()
            .filter(|h| h.trim() != "*")
            .cloned()
            .collect();
        #[cfg_attr(not(feature = "outbound-testing"), allow(unused_mut))]
        let mut transport: Arc<dyn Transport> = Arc::new(HttpsTransport::public());
        #[cfg(feature = "outbound-testing")]
        if let Some(testing) = &settings.testing {
            testing::apply(settings, testing, &mut secrets, &mut transport)?;
        }
        Ok(Some(Arc::new(Self {
            hosts: normalize_hosts(&named)?.into_iter().collect(),
            any_host,
            secrets,
            transport,
        })))
    }

    /// A service with the given parts, for tests.
    #[cfg(test)]
    pub(crate) fn with_parts(
        hosts: &[&str],
        secrets: Option<Arc<dyn SecretProvider>>,
        transport: Arc<dyn Transport>,
    ) -> Arc<Self> {
        Arc::new(Self {
            hosts: hosts
                .iter()
                .filter(|h| **h != "*")
                .map(|h| (*h).to_owned())
                .collect(),
            any_host: hosts.contains(&"*"),
            secrets,
            transport,
        })
    }

    /// Whether `hosts` holds `"*"`.
    #[must_use]
    pub const fn any_host(&self) -> bool {
        self.any_host
    }

    /// How many hosts `hosts` names, `"*"` aside.
    #[must_use]
    pub fn host_count(&self) -> usize {
        self.hosts.len()
    }

    /// The client for one run of `app`, which declared the URL prefixes
    /// `declared`, whose approver approved `approval` for its publisher
    /// (`None`: nothing yet); `None` when it declared none this node can use.
    ///
    /// A run gets a client even with no approval, so a request is refused with
    /// a reason the app can show rather than trapping.
    #[must_use]
    pub fn for_run(
        self: &Arc<Self>,
        app: AppIdentity,
        declared: Vec<String>,
        approval: Option<Approval>,
        context: String,
    ) -> Option<Arc<dyn OutboundHost>> {
        self.for_run_counted(
            app,
            declared,
            approval,
            context,
            Arc::default(),
            Arc::default(),
            Duration::from_millis(TIMEOUT_MS),
            None,
        )
    }

    /// [`Self::for_run`], adding one to `sent` for each request it hands the
    /// transport: a refused or malformed request left nothing and counts
    /// nothing. Every request the run hands it, sent or refused, is recorded in
    /// `audit` under `context` (the node's per-instance outbound audit). Each
    /// waits at most `timeout`, and the redacted text of each streamed answer goes
    /// to `texts` as it is read.
    #[must_use]
    #[allow(
        clippy::too_many_arguments,
        reason = "one run's identity, policy and meters"
    )]
    pub fn for_run_counted(
        self: &Arc<Self>,
        app: AppIdentity,
        declared: Vec<String>,
        approval: Option<Approval>,
        context: String,
        sent: Arc<AtomicU64>,
        audit: Arc<OutboundAudit>,
        timeout: Duration,
        texts: Option<Arc<dyn TextSink>>,
    ) -> Option<Arc<dyn OutboundHost>> {
        self.for_run_metered(
            app,
            declared,
            Arc::new(move || approval.clone()),
            context,
            sent,
            Arc::default(),
            audit,
            timeout,
            texts,
        )
    }

    /// [`Self::for_run_counted`], also adding the body bytes each request it
    /// hands the transport sent and received to `bytes`. The node meters an
    /// app's outbound requests and bytes with it.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "`for_run_counted`'s arguments and the byte counters beside them"
    )]
    pub fn for_run_metered(
        self: &Arc<Self>,
        app: AppIdentity,
        declared: Vec<String>,
        approval: ApprovalCheck,
        context: String,
        sent: Arc<AtomicU64>,
        bytes: Arc<OutboundBytes>,
        audit: Arc<OutboundAudit>,
        timeout: Duration,
        texts: Option<Arc<dyn TextSink>>,
    ) -> Option<Arc<dyn OutboundHost>> {
        let declared: BTreeSet<String> = declared
            .into_iter()
            .filter(|u| u.len() <= MAX_URL && prefix(u).is_some())
            .collect();
        if declared.is_empty() {
            return None;
        }
        Some(Arc::new(RunOutbound {
            service: Arc::clone(self),
            app,
            declared,
            approval,
            context,
            sent,
            bytes,
            audit,
            timeout,
            texts,
        }))
    }

    /// Checks `request` against every rule and fills in its secrets.
    ///
    /// # Errors
    /// The reason it is refused, worded for the app's developer.
    pub fn prepare(
        &self,
        app: &AppIdentity,
        declared: &BTreeSet<String>,
        approval: Option<&Approval>,
        request: OutboundRequest,
    ) -> EyreResult<Prepared> {
        if request.url.len() > MAX_URL {
            bail!("the URL is longer than {MAX_URL} bytes");
        }
        let url = reqwest::Url::parse(&request.url)?;
        if url.scheme() != "https" {
            bail!("only https is allowed");
        }
        if url.fragment().is_some() {
            bail!("a URL with a fragment is not allowed");
        }
        if !url.username().is_empty() || url.password().is_some() {
            bail!("a URL with credentials is not allowed");
        }
        if url.port().is_some_and(|p| p != 443) {
            bail!("only port 443 is allowed");
        }
        let host = match url.host() {
            Some(url::Host::Domain(d)) => d.to_ascii_lowercase(),
            _ => bail!("the URL must name a host by DNS name, not an address"),
        };
        if !self.any_host && !self.hosts.contains(&host) {
            bail!("{host} is not a host this node's operator allows");
        }
        let Some(under) = covering(declared, &url) else {
            bail!(
                "{} is under no URL prefix this app's manifest declares under `outbound`",
                request.url
            );
        };
        let approved = approval.is_some_and(|a| {
            a.prefixes
                .iter()
                .filter_map(|p| prefix(p))
                .any(|p| covers(&p, &url))
        });
        if !approved {
            // Reviewed means the approver saw this prefix: left out of the set,
            // it was declined or revoked. Never reviewed, under an approval the
            // approver did make, it is new in a later version of the app.
            if approval.is_some_and(|a| !a.reviewed.iter().any(|r| r == under)) {
                bail!(
                    "{AWAITING_APPROVAL}: {under} is a URL prefix this app declares that \
                     its approver (the app's organization, or the operator) has not \
                     been asked to approve yet"
                );
            }
            bail!("{NOT_APPROVED}: {under} is not approved for this app");
        }
        if request.headers.len() > MAX_HEADERS {
            bail!("at most {MAX_HEADERS} headers");
        }
        if request.body.len() > MAX_REQUEST_BODY {
            bail!("the body is longer than {MAX_REQUEST_BODY} bytes");
        }
        if request.method == OutboundMethod::Get && !request.body.is_empty() {
            bail!("a GET has no body");
        }

        refuse_placeholder(&request).map_err(secret_refused)?;

        // The credentials the release binds to this host and a path prefix covering this
        // request's path (normalized by the URL parser, so `..` and `%2e%2e` are gone): the
        // node attaches each itself. A request to another path of the host gets none, and
        // goes out as any other request under an approved prefix would: no key rides on it,
        // so refusing it would only break the host's public endpoints.
        let bound: Vec<(&String, &BundleSecret)> = app
            .secrets
            .iter()
            .filter(|(_, s)| s.host.eq_ignore_ascii_case(&host) && s.applies_to(url.path()))
            .collect();
        let mut headers = Vec::with_capacity(request.headers.len() + bound.len());
        let mut content_type = None;
        let mut stream = false;
        for (name, value) in request.headers {
            let lower = name.to_ascii_lowercase();
            if lower == STREAM_HEADER {
                if value != STREAM_SSE {
                    bail!("header {STREAM_HEADER} takes {STREAM_SSE:?}");
                }
                stream = true;
                continue;
            }
            if name.is_empty()
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || name.len() + value.len() > MAX_HEADER_BYTES
                || value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
            {
                bail!("header {name:?} is malformed or too long");
            }
            if is_forbidden_header(&lower) {
                bail!("header {name} may not be set");
            }
            if let Some((secret, _)) = bound.iter().find(|(_, s)| {
                matches!(s.placement(), Some(SecretPlacement::Header { name: h, .. }) if h == lower)
            }) {
                return Err(binding_refused(
                    secret,
                    eyre!(
                        "header {name} carries secret {secret}, which this app's manifest binds \
                         to it for {host}: the node sets it, so the request may not ({SECRETS_DOCS})"
                    ),
                ));
            }
            if lower == "content-type" {
                content_type = Some(value.clone());
            }
            headers.push((name, Zeroizing::new(value)));
        }
        let mut body = Zeroizing::new(request.body);
        let mut used = Vec::new();
        let mut attached = Vec::new();
        let mut meters = Vec::new();
        for (name, secret) in bound {
            let Some((value, meter)) = self
                .value_of(app, name, &host)
                .map_err(|e| binding_refused(name, e))?
            else {
                if secret.required {
                    return Err(binding_refused(
                        name,
                        eyre!(
                            "secret {name} has no value for this app: its owner, its deployment \
                             or this node's operator sets it"
                        ),
                    ));
                }
                continue;
            };
            match secret.placement() {
                Some(SecretPlacement::Header {
                    name: header,
                    format,
                }) => {
                    let filled =
                        Zeroizing::new(format.replacen(SECRET_FORMAT_SLOT, value.as_str(), 1));
                    if header.len() + filled.len() > MAX_HEADER_BYTES
                        || filled.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
                    {
                        return Err(binding_refused(
                            name,
                            eyre!("secret {name}'s value does not fit a header"),
                        ));
                    }
                    headers.push((header.to_owned(), filled));
                }
                Some(SecretPlacement::BodyField(field)) => {
                    if request.method == OutboundMethod::Get {
                        return Err(binding_refused(
                            name,
                            eyre!(
                                "secret {name} is bound to body field {field:?}, and a GET has \
                                 no body"
                            ),
                        ));
                    }
                    body = with_body_field(content_type.as_deref(), &body, field, &value).map_err(
                        |why| {
                            binding_refused(
                                name,
                                eyre!("secret {name} is bound to body field {field:?}: {why}"),
                            )
                        },
                    )?;
                }
                // `check_secrets` refused it at install.
                None => {
                    return Err(binding_refused(
                        name,
                        eyre!("secret {name} is bound to no place"),
                    ))
                }
            }
            used.push(value);
            attached.push(name.clone());
            meters.extend(meter);
        }
        let text = if stream {
            stream_text(&app.secrets, &attached)?
        } else {
            None
        };
        let redactor = Redactor::new(&used).map_err(secret_refused)?;
        Ok(Prepared {
            method: request.method,
            url,
            host,
            headers,
            body,
            timeout: Duration::from_millis(TIMEOUT_MS),
            secrets: used,
            attached,
            redactor,
            stream,
            text,
            meters,
        })
    }

    /// The value of secret `name` for `app`, to attach to a request to `host`, and its
    /// ceiling: the instance's own (or its deployment's), else the cluster operator's, else
    /// this node's operator's, either only when its hosts name `host` too; `None` when none
    /// has one. A ceiling reached refuses it ([`SECRET_LIMIT_REACHED`]): it is not attached,
    /// and no other value takes its place.
    fn value_of(
        &self,
        app: &AppIdentity,
        name: &str,
        host: &str,
    ) -> EyreResult<Option<(Zeroizing<String>, Option<SecretMeterRef>)>> {
        if let Some(value) = app.own.0.get(name) {
            return Ok(Some((value.clone(), None)));
        }
        let secret = match (app.operator.get(name), &self.secrets) {
            (Some(cluster), _) => Some(cluster.clone()),
            (None, Some(provider)) => provider.secret(app, name)?,
            (None, None) => None,
        };
        let Some(secret) = secret else {
            return Ok(None);
        };
        if !secret.hosts.iter().any(|h| h == host) {
            bail!("the operator binds secret {name} to other hosts than {host}");
        }
        if let Some(meter) = &secret.meter {
            meter.0.admit().map_err(|limit| {
                eyre!(
                    "{SECRET_LIMIT_REACHED}: the cluster operator's limit of {limit} on a \
                     credential this request needs is reached, so the node does not attach it \
                     and the request is not sent until the month turns (UTC) or the operator \
                     raises the limit"
                )
            })?;
        }
        Ok(Some((secret.value, secret.meter)))
    }
}

/// Refuses a request that still writes the retired `{{secret:NAME}}` anywhere: in its
/// URL (as written or percent-encoded), a header or its body. It would never be filled
/// in, and the developer should learn why rather than send it.
fn refuse_placeholder(request: &OutboundRequest) -> EyreResult<()> {
    let needle = SECRET_PLACEHOLDER.as_bytes();
    let url = request.url.to_ascii_lowercase();
    let in_url = url.contains(SECRET_PLACEHOLDER) || url.contains("%7b%7bsecret:");
    let in_headers = request
        .headers
        .iter()
        .any(|(n, v)| n.contains(SECRET_PLACEHOLDER) || v.contains(SECRET_PLACEHOLDER));
    if in_url || in_headers || find(&request.body, needle).is_some() {
        bail!(
            "{PLACEHOLDER_REFUSED}: bind the secret to a header or body field of its host in \
             the manifest's `secrets`, and the node attaches it ({SECRETS_DOCS})"
        );
    }
    Ok(())
}

/// `body` with the top-level `field` set to `value`: appended to a form-urlencoded body,
/// or inserted first into a JSON object, the app's bytes otherwise as they were. Refused
/// when the body sets `field` itself, or is neither (by its `Content-Type`).
fn with_body_field(
    content_type: Option<&str>,
    body: &[u8],
    field: &str,
    value: &str,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let media = media_type(content_type);
    let mut out = Zeroizing::new(Vec::with_capacity(
        body.len() + field.len() + value.len() + 8,
    ));
    if media == "application/x-www-form-urlencoded" {
        if url::form_urlencoded::parse(body).any(|(k, _)| k == field) {
            return Err("the node sets it, so the request's body may not".to_owned());
        }
        out.extend_from_slice(body);
        if !body.is_empty() && !body.ends_with(b"&") {
            out.push(b'&');
        }
        let pair = Zeroizing::new(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair(field, value)
                .finish(),
        );
        out.extend_from_slice(pair.as_bytes());
        return Ok(out);
    }
    if media == "application/json" || media.ends_with("+json") {
        let text = if body.iter().all(u8::is_ascii_whitespace) {
            &b"{}"[..]
        } else {
            body
        };
        let parsed: serde_json::Value = serde_json::from_slice(text)
            .map_err(|_| "the request's JSON body does not parse".to_owned())?;
        let Some(object) = parsed.as_object() else {
            return Err("the request's JSON body is not an object".to_owned());
        };
        if object.contains_key(field) {
            return Err("the node sets it, so the request's body may not".to_owned());
        }
        // Splice after the opening brace, so the value never sits in a `Value`.
        let open = text
            .iter()
            .position(|b| *b == b'{')
            .ok_or_else(|| "the request's JSON body is not an object".to_owned())?;
        let key = serde_json::to_string(field).map_err(|e| e.to_string())?;
        let quoted = Zeroizing::new(serde_json::to_string(value).map_err(|e| e.to_string())?);
        out.extend_from_slice(&text[..=open]);
        out.extend_from_slice(key.as_bytes());
        out.push(b':');
        out.extend_from_slice(quoted.as_bytes());
        if !object.is_empty() {
            out.push(b',');
        }
        out.extend_from_slice(&text[open + 1..]);
        return Ok(out);
    }
    Err("the request needs a form-urlencoded or JSON body, by its Content-Type".to_owned())
}

/// Where a streamed answer carries its text, by the `attached` bindings: each must say, and
/// all alike, or a secret echoed across events would pass unredacted.
fn stream_text(
    bound: &BTreeMap<String, BundleSecret>,
    attached: &[String],
) -> EyreResult<Option<String>> {
    let mut text = None;
    for name in attached {
        let Some(stream) = bound.get(name).and_then(|b| b.stream.as_ref()) else {
            return Err(binding_refused(
                name,
                eyre!("secret {name}'s binding declares no stream.text, so a request carrying it may not ask for a stream"),
            ));
        };
        if *text.get_or_insert(&stream.text) != &stream.text {
            return Err(binding_refused(
                name,
                eyre!("secret {name}'s stream.text differs from another binding's on this request"),
            ));
        }
    }
    Ok(text.cloned())
}

/// A `Content-Type`'s media type, lower case.
fn media_type(content_type: Option<&str>) -> String {
    content_type
        .and_then(|c| c.split(';').next())
        .map(|m| m.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

/// One run's client: the service, bound to the run's app and its declared URLs.
struct RunOutbound {
    service: Arc<OutboundService>,
    app: AppIdentity,
    declared: BTreeSet<String>,
    approval: ApprovalCheck,
    context: String,
    /// Requests handed to the transport.
    sent: Arc<AtomicU64>,
    /// The body bytes those requests sent and received.
    bytes: Arc<OutboundBytes>,
    /// The node's outbound audit, recorded under `context`.
    audit: Arc<OutboundAudit>,
    timeout: Duration,
    /// Where the run's streamed text goes as it is read.
    texts: Option<Arc<dyn TextSink>>,
}

impl fmt::Debug for RunOutbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunOutbound")
            .field("app", &self.app)
            .field("declared", &self.declared)
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}

impl OutboundHost for RunOutbound {
    fn send(&self, request: &[u8]) -> Result<Vec<u8>, String> {
        let started = Instant::now();
        let audit = &self.audit;
        let request = match OutboundRequest::try_from_slice(request) {
            Ok(request) => request,
            Err(e) => {
                audit.record(&self.context, AuditEntry::malformed(audit::now_ms()));
                return Err(format!("a malformed outbound request: {e}"));
            }
        };
        let mut entry = AuditEntry::of(&request, audit::now_ms());
        // The host alone, for the log: the rest of the URL (its path and query) is the
        // app's, and can carry a user's data or a token.
        let host = reqwest::Url::parse(&request.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
        let prepared = match self.service.prepare(
            &self.app,
            &self.declared,
            (self.approval)().as_ref(),
            request,
        ) {
            Ok(prepared) => Prepared {
                timeout: self.timeout,
                ..prepared
            },
            Err(reason) => {
                entry.failure = Some(audit::refusal_kind(&reason));
                entry.secrets = audit::refused_binding(&reason);
                audit.record(&self.context, entry);
                // The node's name for the refusal, never its words: they quote the
                // request (its URL, a header or secret name the guest wrote) and this
                // line ships to the operator's log. The guest gets the words.
                let reason = reason.to_string();
                warn!(
                    context = %self.context,
                    package = %self.app.package,
                    host = host.as_deref().unwrap_or("-"),
                    refusal = refusal_kind(&reason),
                    "outbound request refused"
                );
                return Err(reason);
            }
        };
        entry.secrets = audit::secret_names(&prepared.attached);
        let answer = self.service.transmit(self, &prepared, started);
        match answer {
            Ok((status, body)) => {
                // The size the run gets: `transmit` already redacted the body.
                entry.status = Some(status);
                entry.response_bytes = body.len() as u64;
                audit.record(&self.context, entry);
                borsh::to_vec(&OutboundResponse { status, body }).map_err(|e| e.to_string())
            }
            Err(reason) => {
                // Only that it failed in transit, never the transport's words.
                entry.failure = Some(AuditFailure::Failed);
                audit.record(&self.context, entry);
                Err(reason)
            }
        }
    }
}

impl OutboundService {
    /// Sends a prepared request, counts it in `sent` and its body bytes in
    /// `bytes`, logs it (with the prefix of `declared` that covers it, never its
    /// path) and redacts its secrets from the answer: every request ends here.
    fn transmit(
        &self,
        run: &RunOutbound,
        prepared: &Prepared,
        started: Instant,
    ) -> Result<(u16, Vec<u8>), String> {
        let RunOutbound {
            app,
            context,
            sent,
            bytes,
            declared,
            texts,
            ..
        } = run;
        let _before = sent.fetch_add(1, Ordering::Relaxed);
        for meter in &prepared.meters {
            meter.0.sent();
        }
        // The answer, the body bytes the host sent and the status it answered: an event
        // stream's run gets only the text its events carry, but every byte the host sent
        // was received, a body that failed part-way (the timeout, its size, a reset)
        // included, and its request was answered once the status came.
        let (answer, read, head) = if prepared.stream {
            let mut streamed = Streamed::new(
                &prepared.redactor,
                prepared.text.as_deref(),
                texts.as_deref(),
            );
            let done = self.transport.send_streamed(prepared, &mut streamed);
            let (read, head) = (streamed.read(), streamed.status());
            (done.and_then(|()| streamed.finish()), read, head)
        } else {
            let answer = self.transport.send(prepared);
            let (read, head) = answer
                .as_ref()
                .map_or((0, None), |(status, body)| (body.len(), Some(*status)));
            (answer, read, head)
        };
        bytes.add_received(read);
        let (status, body) = match answer {
            Ok(answer) => {
                bytes.add_sent(Some(answer.0), prepared.body.len());
                answer
            }
            Err(error) => {
                bytes.add_sent(head, prepared.body.len());
                // Only the kind the node names, never the transport's words: they can
                // quote what was sent (a secret, in any encoding), and this line ships
                // to the operator's log while the reason goes to the guest.
                let kind = FailureKind::of(&error);
                warn!(
                    context = %context,
                    package = %app.package,
                    host = %prepared.host,
                    prefix = covering(declared, &prepared.url).map_or("-", String::as_str),
                    kind = kind.as_str(),
                    "outbound request failed"
                );
                return Err(format!(
                    "the request to {} failed: {}",
                    prepared.host,
                    kind.as_str()
                ));
            }
        };
        let body = prepared.redactor.redact(body);
        info!(
            context = %context,
            package = %app.package,
            host = %prepared.host,
            // The manifest's prefix that covers the URL, not its path: a path can
            // name a user (`/users/{email}`), a prefix is what the app declared.
            prefix = covering(declared, &prepared.url).map_or("-", String::as_str),
            status,
            request_bytes = prepared.body.len(),
            response_bytes = body.len(),
            secrets = prepared.secrets.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "outbound request"
        );
        Ok((status, body))
    }
}

/// HTTPS through reqwest: no proxy, no redirect, a capped response, and in
/// production a resolver that answers only public addresses.
struct HttpsTransport {
    resolver: Arc<dyn reqwest::dns::Resolve>,
    /// Roots trusted instead of the built-in ones; only tests set any.
    roots: Vec<reqwest::Certificate>,
}

impl fmt::Debug for HttpsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpsTransport")
            .field("roots", &self.roots.len())
            .finish_non_exhaustive()
    }
}

impl HttpsTransport {
    /// What a node uses: public addresses only, the built-in roots.
    fn public() -> Self {
        Self {
            resolver: Arc::new(PublicOnly),
            roots: Vec::new(),
        }
    }
}

impl HttpsTransport {
    /// `request` ready to send: no proxy, no redirect, this transport's resolver and roots.
    fn request(&self, request: &Prepared) -> EyreResult<reqwest::RequestBuilder> {
        let mut client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver2(Arc::clone(&self.resolver))
            .connect_timeout(request.timeout)
            .timeout(request.timeout);
        if !self.roots.is_empty() {
            client = client.tls_built_in_root_certs(false);
            for root in &self.roots {
                client = client.add_root_certificate(root.clone());
            }
        }
        let client = client.build()?;
        let method = match request.method {
            OutboundMethod::Get => reqwest::Method::GET,
            OutboundMethod::Post => reqwest::Method::POST,
            OutboundMethod::Put => reqwest::Method::PUT,
            OutboundMethod::Patch => reqwest::Method::PATCH,
            OutboundMethod::Delete => reqwest::Method::DELETE,
        };
        let mut builder = client.request(method, request.url.clone());
        if !request.body.is_empty() {
            builder = builder.body(request.body.to_vec());
        }
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        Ok(builder)
    }
}

impl Transport for HttpsTransport {
    fn send(&self, request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
        run_blocking(async {
            let response = self.request(request)?.send().await?;
            let status = response.status().as_u16();
            let body = read_capped(response, MAX_RESPONSE_BODY).await?;
            Ok((status, body))
        })?
    }

    fn send_streamed(
        &self,
        request: &Prepared,
        sink: &mut (dyn ResponseSink + Send),
    ) -> EyreResult<()> {
        run_blocking(async {
            let mut response = self.request(request)?.send().await?;
            let event_stream = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| media_type(Some(v)) == "text/event-stream");
            sink.head(response.status().as_u16(), event_stream)?;
            while let Some(chunk) = response.chunk().await? {
                sink.chunk(&chunk)?;
            }
            Ok(())
        })?
    }
}

/// A resolver that refuses a name with any non-public address, so a request
/// never reaches the node's own network, whatever the name resolves to.
#[derive(Debug)]
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 443))
                .await?
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} resolves to nothing").into());
            }
            if let Some(bad) = addrs.iter().find(|a| !is_public(a.ip())) {
                return Err(format!(
                    "{host} resolves to {}, which is not a public address",
                    bad.ip()
                )
                .into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Whether `ip` is a globally routable unicast address: IPv4 outside the
/// special-purpose ranges, IPv6 in 2000::/3 outside the non-global entries of the
/// [IANA IPv6 Special-Purpose Address Registry](https://www.iana.org/assignments/iana-ipv6-special-registry/iana-ipv6-special-registry.xhtml).
#[must_use]
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || a == 0
                || (a == 100 && (64..128).contains(&b)) // shared address space
                || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
                || (a == 198 && (b == 18 || b == 19)) // benchmarking
                || a >= 240) // reserved
        }
        IpAddr::V6(v6) => {
            // `::ffff:a.b.c.d` (mapped) and `::a.b.c.d` (IPv4-compatible, deprecated)
            // are classified as the IPv4 address they carry; `::` and `::1` become
            // `0.0.0.0` and `0.0.0.1`, which are not public either.
            if let Some(v4) = v6.to_ipv4() {
                return is_public(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            // Only 2000::/3 is global unicast. Outside it lie the reserved ::/8
            // (discard 100::/64 among it), NAT64 64:ff9b::/96 and 64:ff9b:1::/48
            // (an IPv4 address behind them), SRv6 SIDs 5f00::/16, unique local
            // fc00::/7, link-local fe80::/10, site-local fec0::/10 and multicast.
            (seg[0] & 0xe000) == 0x2000
                && !(seg[0] == 0x2001 && seg[1] < 0x0200 // IETF protocol assignments 2001::/23: Teredo, benchmarking, ORCHIDv2
                    || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
                    || seg[0] == 0x2002 // 6to4: an IPv4 address behind it
                    || (seg[0] == 0x3fff && seg[1] < 0x1000)) // documentation 3fff::/20
        }
    }
}

/// Why a request to an upstream failed, as the node names it. Only this reaches
/// the guest and the node's log: the transport's own words can quote the request,
/// secrets included, and an upstream controls part of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// No answer within the timeout.
    Timeout,
    /// No connection: the name did not resolve to a public address, or the
    /// connection or TLS handshake failed.
    Connect,
    /// The answer was longer than [`MAX_RESPONSE_BODY`].
    TooLarge,
    /// The upstream answered with a redirect, which is never followed.
    Redirect,
    /// A streamed answer the node could not read: cut short, malformed or an event too long.
    Stream,
    /// Anything else.
    Other,
}

impl FailureKind {
    /// The kind of `error`, from its typed causes only.
    #[must_use]
    pub fn of(error: &eyre::Report) -> Self {
        for cause in error.chain() {
            if cause.downcast_ref::<ResponseTooLarge>().is_some() {
                return Self::TooLarge;
            }
            if cause.downcast_ref::<BadStream>().is_some() {
                return Self::Stream;
            }
            if let Some(e) = cause.downcast_ref::<reqwest::Error>() {
                if e.is_timeout() {
                    return Self::Timeout;
                }
                if e.is_redirect() {
                    return Self::Redirect;
                }
                if e.is_connect() {
                    return Self::Connect;
                }
            }
        }
        Self::Other
    }

    /// The kind's name, as logged and as the guest reads it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Connect => "connect",
            Self::TooLarge => "too large",
            Self::Redirect => "redirect",
            Self::Stream => "bad stream",
            Self::Other => "other",
        }
    }
}

/// An answer longer than the cap.
#[derive(Debug)]
pub(crate) struct ResponseTooLarge(pub(crate) usize);

impl fmt::Display for ResponseTooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the response is longer than {} bytes", self.0)
    }
}

impl std::error::Error for ResponseTooLarge {}

async fn read_capped(mut response: reqwest::Response, max: usize) -> EyreResult<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(ResponseTooLarge(max).into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > max {
            return Err(ResponseTooLarge(max).into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Runs `future` to completion on a runtime of its own. A run executes on a
/// blocking thread, and each request gets a fresh client, so no connection is
/// shared between runs or apps.
fn run_blocking<T: Send>(future: impl core::future::Future<Output = T> + Send) -> EyreResult<T> {
    let run = move || -> EyreResult<T> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(runtime.block_on(future))
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return run();
    };
    // Called from a runtime's thread (merod runs WASM on its workers): a
    // runtime cannot start inside another, so the request gets a thread of its
    // own, and a multi-threaded runtime moves its other tasks off this one.
    let on_thread = move || {
        std::thread::scope(|s| {
            s.spawn(run)
                .join()
                .map_err(|_| eyre!("the outbound request panicked"))?
        })
    };
    match handle.runtime_flavor() {
        tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(on_thread),
        _ => on_thread(),
    }
}

/// A declared prefix this node can match against: `https`, a DNS host, no
/// credentials, query or fragment. `None` for anything else, which then
/// covers nothing.
/// The prefix in `declared` that covers `url`, if any.
fn covering<'a>(declared: &'a BTreeSet<String>, url: &reqwest::Url) -> Option<&'a String> {
    declared
        .iter()
        .find(|d| prefix(d).is_some_and(|p| covers(&p, url)))
}

/// A refusal as the node's log names it: the word an app matches on
/// ([`OutboundRefusal::word`]) for an approval refusal, `Invalid` for any other
/// (a URL, header, size or secret the app got wrong). The full reason goes
/// to the guest only.
///
/// [`OutboundRefusal::word`]: calimero_primitives::outbound::OutboundRefusal::word
#[must_use]
pub fn refusal_kind(reason: &str) -> &'static str {
    calimero_primitives::outbound::OutboundRefusal::of(reason).map_or(
        "Invalid",
        calimero_primitives::outbound::OutboundRefusal::word,
    )
}

fn prefix(declared: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(declared).ok()?;
    let usable = url.scheme() == "https"
        && matches!(url.host(), Some(url::Host::Domain(_)))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    usable.then_some(url)
}

/// Whether `prefix` covers `url`: the same host and port, and a path equal to
/// the prefix's or below it at a `/`. Both paths are the parser's normalized
/// ones, so a `..` cannot climb out of the prefix.
fn covers(prefix: &reqwest::Url, url: &reqwest::Url) -> bool {
    if prefix.host_str() != url.host_str()
        || prefix.port_or_known_default() != url.port_or_known_default()
    {
        return false;
    }
    let (base, path) = (prefix.path(), url.path());
    path == base
        || (base.ends_with('/') && path.starts_with(base))
        || path
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// `report` as a [`SecretRefused`] naming no binding, its message unchanged.
fn secret_refused(report: eyre::Report) -> eyre::Report {
    eyre::Report::new(SecretRefused {
        reason: report.to_string(),
        binding: None,
    })
}

/// `report` as a [`SecretRefused`] of the binding `name`, its message unchanged.
fn binding_refused(name: &str, report: eyre::Report) -> eyre::Report {
    eyre::Report::new(SecretRefused {
        reason: report.to_string(),
        binding: Some(name.to_owned()),
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn is_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn normalize_hosts(hosts: &[String]) -> EyreResult<Vec<String>> {
    hosts
        .iter()
        .map(|h| {
            let h = h.trim().to_ascii_lowercase();
            let valid = !h.is_empty()
                && h.len() <= 253
                && h.contains('.')
                && h.parse::<IpAddr>().is_err()
                && h.split('.').all(|label| {
                    !label.is_empty()
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                });
            if valid {
                Ok(h)
            } else {
                Err(eyre!("{h:?} is not a DNS host name"))
            }
        })
        .collect()
}

#[cfg(feature = "outbound-testing")]
mod testing;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod transport_tests;

#[cfg(test)]
mod log_tests;
