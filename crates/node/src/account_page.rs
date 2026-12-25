//! The account page: where an app sends a person to sign up or in with a passkey held to no site.
//!
//! Spec: [The account page](https://calimero-network.github.io/core/protocol/consent-page/#the-account-page)
//!
//! A sign-up through a deployment that names a sign-up gate goes to the gate before any passkey
//! is made, and goes on with the gate's signed admission for its request (`check_admission`).

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use axum::Json;
use calimero_identity::{b64url, from_b64url, random};
use ring::{aead, agreement, hkdf};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

use crate::api::{AppOrigin, PageBinding, Principal};
use crate::consent_page::{
    self, answered, inline_page, is_request_id, new_request_id, page_post, page_script, serve_page,
    MAX_INVITE_TOKEN_BYTES,
};
use crate::error::ApiError;
use crate::node::Node;
use crate::proof::{
    admission_message, check_holder_key, verify_admission_signature, HOLDER_PROOF_SKEW_SECS,
};
use crate::system::SignUpGate;
use crate::types::{now_secs, HolderProof};

mod manage;
pub use manage::ManageGrants;

pub const ACCOUNT_REQUEST_TTL: u64 = 10 * 60; // how long a request waits for its page
pub const MAX_ACCOUNT_REQUESTS: usize = 1_000; // requests one node holds at once
pub const MAX_ACCOUNT_BODY_BYTES: usize = 64 * 1024; // the largest body a request or page post takes
const SEAL_KEY_BYTES: usize = 65; // an uncompressed P-256 point
pub const SEAL_INFO: &str = "calimero.account-page.v1"; // HKDF label, apart from the served-page handoff's
const SEALED_VERSION: u32 = 1; // the sealed answer's JSON `v`
const MAX_DEPLOYMENT_ID_BYTES: usize = 128; // the longest deployment id a request names
pub const MAX_ADMISSION_SECS: u64 = 15 * 60; // the longest an admission lasts past the time the node checks it
const MAX_ADMISSION_SIGNATURE_BYTES: usize = 128; // past a base64url Ed25519 signature
const GATE_REQUEST_PARAM: &str = "request"; // the gate URL's query: the request id
const GATE_DEPLOYMENT_PARAM: &str = "deployment"; // the gate URL's query: the deployment
const GATE_RETURN_PARAM: &str = "return"; // the gate URL's query: the page to come back to

const PAGE_HTML: &str = include_str!("account_page/page.html");
const PAGE_CSS: &str = include_str!("account_page/page.css");
const PAGE_JS: &str = include_str!("account_page/page.js");

/// The page, with the consent page's style and its own.
static PAGE: LazyLock<(String, String)> = LazyLock::new(|| {
    let style = format!("{}\n{PAGE_CSS}", consent_page::PAGE_CSS);
    inline_page(PAGE_HTML, &style, &page_script(PAGE_JS))
});

/// Whether the page signs a new account up or an existing one in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    SignUp,
    SignIn,
}

/// `POST /account/requests`: an app asks the node to sign its user up or in on the account page.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountRequestBody {
    package: String,
    return_to: String,
    /// The app's non-extractable P-256 key the session is bound to (`RefreshRecord::holder`).
    holder_key: String,
    /// The P-256 key (base64url of its uncompressed point) the answer is sealed to.
    seal_key: String,
    mode: Mode,
    #[serde(default)]
    invite: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// The deployment the app's page comes from: one offering `package`, and the one whose
    /// host `returnTo` is, when it is a deployment's host.
    #[serde(default)]
    deployment: Option<String>,
    /// The packages the session may open in the same browser without the passkey again
    /// (`RefreshRecord::opens`).
    #[serde(default)]
    opens: BTreeSet<String>,
}

/// `POST /account/requests/{request}/open`: the session that opens the request's app.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenBody {
    refresh_token: String,
    /// The proof by that session's holder key, as a refresh carries.
    #[serde(default)]
    holder_proof: Option<HolderProof>,
}

/// `POST /account/requests/{request}/open`: where to send the person, the app's session sealed
/// in its fragment.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRequestOpened {
    redirect: String,
}

/// `POST /account/requests`: the request, the page to send the person to and when it lapses.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRequestMade {
    request_id: String,
    url: String,
    expires_at: u64,
}

/// A request this node holds. It names an invite token, so it never shows in a `Debug` print.
#[derive(Clone)]
struct AccountRequest {
    /// The packages the session may open ([`crate::api::opens_for`]).
    opens: BTreeSet<String>,
    mode: Mode,
    /// The package and origin the session is bound to, and the app's holder key.
    from: AppOrigin,
    holder: String,
    seal_key: Vec<u8>,
    return_to: Url,
    /// The deployment the person comes through ([`deployment_of`]).
    deployment: Option<String>,
    invite: Option<String>,
    name: String,
    /// The app's display name and publisher, from its newest release.
    app_name: Option<String>,
    publisher: Option<String>,
    expires_at: u64,
    /// The ceremony the page began last: the only one it may finish.
    challenge: Option<String>,
    /// A finish is under way: the passkey's answer is taken once.
    finishing: bool,
    /// The account a sign-up on this page created, once it did: the ceremony is over, and
    /// only the setup that follows it ([`Setup`]) is left.
    signed_up: Option<SignedUp>,
    /// The deployment's sign-up gate admitted this request ([`check_admission`]).
    admitted: bool,
}

/// A sign-up's account, and what the page proves it is the page that made it with.
#[derive(Clone)]
struct SignedUp {
    account: String,
    /// SHA-256 of the setup key the finish answered the page (never the app).
    key_hash: [u8; 32],
    /// Where the page sends the person once setup is done or skipped.
    redirect: String,
}

impl AccountRequest {
    fn binding(&self) -> PageBinding {
        PageBinding {
            from: self.from.clone(),
            holder: self.holder.clone(),
            opens: self.opens.clone(),
        }
    }
}

/// The account requests this node issued.
#[derive(Default)]
pub struct AccountRequests {
    open: Mutex<HashMap<String, AccountRequest>>,
}

impl AccountRequests {
    /// The live requests, the expired ones dropped.
    fn open(&self, now: u64) -> MutexGuard<'_, HashMap<String, AccountRequest>> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|_, r| r.expires_at > now);
        open
    }

    /// Keep `req` under a new id. A full node displaces the request closest to lapsing, never
    /// one finishing: requests need no session, so a flood must not lock others out.
    fn insert(&self, node_id: u64, req: AccountRequest, now: u64) -> Result<String, ApiError> {
        let mut open = self.open(now);
        if open.len() >= MAX_ACCOUNT_REQUESTS {
            let oldest = open
                .iter()
                .filter(|(_, r)| !r.finishing)
                .min_by_key(|(_, r)| r.expires_at)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else {
                return Err(ApiError::new(
                    429,
                    "RATE_LIMITED",
                    "too many account requests on this node; try again shortly",
                ));
            };
            let _displaced = open.remove(&oldest);
        }
        let id = new_request_id(node_id);
        let _prev = open.insert(id.clone(), req);
        Ok(id)
    }

    /// The request `id`, unless it expired or was used (its sign-up done included).
    fn get(&self, id: &str, now: u64) -> Result<AccountRequest, ApiError> {
        self.open(now)
            .get(id)
            .filter(|r| r.signed_up.is_none())
            .cloned()
            .ok_or_else(unknown_request)
    }

    /// The request `id`, its ceremony still to run.
    fn live<'a>(
        open: &'a mut HashMap<String, AccountRequest>,
        id: &str,
    ) -> Result<&'a mut AccountRequest, ApiError> {
        open.get_mut(id)
            .filter(|r| r.signed_up.is_none())
            .ok_or_else(unknown_request)
    }

    /// Note the ceremony the page began: the one its finish must name. Answers the one it
    /// supersedes, which the node then forgets, so a page holds one ceremony at a time.
    fn began(&self, id: &str, challenge: String, now: u64) -> Result<Option<String>, ApiError> {
        let mut open = self.open(now);
        let r = Self::live(&mut open, id)?;
        if r.finishing {
            return Err(finishing());
        }
        Ok(r.challenge.replace(challenge))
    }

    /// Start finishing ceremony `challenge`: only the one the page began last, one finish at
    /// a time. The request is held until the answer settles it ([`Finishing`]).
    fn finish(&self, id: &str, challenge: &str, now: u64) -> Result<Finishing<'_>, ApiError> {
        let mut open = self.open(now);
        let r = Self::live(&mut open, id)?;
        if r.finishing {
            return Err(finishing());
        }
        if r.challenge.as_deref() != Some(challenge) {
            return Err(ApiError::bad_request(
                "WRONG_CHALLENGE",
                "not the ceremony this page began",
            ));
        }
        r.finishing = true;
        Ok(Finishing {
            requests: self,
            id: id.to_owned(),
            request: r.clone(),
            settled: false,
        })
    }

    /// A finish that did not open a session: the page may go on with `next` (a sign-up's
    /// confirmation), else begins again.
    fn unfinished(&self, id: &str, next: Option<String>, now: u64) {
        if let Some(r) = self.open(now).get_mut(id) {
            r.finishing = false;
            r.challenge = next;
        }
    }

    /// The request, gone: its session was handed off, or the person cancelled.
    fn take(&self, id: &str, now: u64) -> Result<AccountRequest, ApiError> {
        let mut open = self.open(now);
        if Self::live(&mut open, id)?.finishing {
            return Err(finishing());
        }
        open.remove(id).ok_or_else(unknown_request)
    }

    /// A sign-up's finish created `account`: the request now holds only its setup, for
    /// another [`ACCOUNT_REQUEST_TTL`], open to the page that knows `key`.
    fn signed_up(&self, id: &str, account: String, key: &[u8], redirect: String, now: u64) {
        if let Some(r) = self.open(now).get_mut(id) {
            r.finishing = false;
            r.challenge = None;
            r.expires_at = now + ACCOUNT_REQUEST_TTL;
            r.signed_up = Some(SignedUp {
                account,
                key_hash: calimero_identity::sha256(key),
                redirect,
            });
        }
    }

    /// The account request `id` signed up, for the page that shows its setup `key`.
    fn setup(&self, id: &str, key: &str, now: u64) -> Result<SignedUp, ApiError> {
        let key = from_b64url(key).map_err(|_| wrong_setup_key())?;
        let open = self.open(now);
        let done = open
            .get(id)
            .and_then(|r| r.signed_up.clone())
            .ok_or_else(unknown_request)?;
        if done.key_hash != calimero_identity::sha256(&key) {
            return Err(wrong_setup_key());
        }
        Ok(done)
    }

    /// The gate admitted request `id`'s sign-up.
    fn admitted(&self, id: &str, now: u64) -> Result<(), ApiError> {
        Self::live(&mut self.open(now), id)?.admitted = true;
        Ok(())
    }

    /// Let request `id` lapse now, as its [`ACCOUNT_REQUEST_TTL`] would.
    #[cfg(feature = "testing")]
    pub fn lapse(&self, id: &str) {
        if let Some(r) = self.open(0).get_mut(id) {
            r.expires_at = 0;
        }
    }

    /// The request, gone once its finish opened a session.
    fn done(&self, id: &str, now: u64) {
        let _gone = self.open(now).remove(id);
    }
}

/// A finish under way. One dropped unsettled lets the request go again, so a request is
/// never held as finishing from a full pool's eviction.
struct Finishing<'a> {
    requests: &'a AccountRequests,
    id: String,
    request: AccountRequest,
    settled: bool,
}

impl Finishing<'_> {
    /// The finish said how it went (`unfinished`, `done`, `signed_up`).
    fn settle(&mut self) {
        self.settled = true;
    }
}

impl Drop for Finishing<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.requests.unfinished(&self.id, None, now_secs());
        }
    }
}

fn unknown_request() -> ApiError {
    ApiError::not_found("unknown, used or expired account request; ask the app to start again")
}

fn wrong_setup_key() -> ApiError {
    ApiError::forbidden("not the page that signed this account up")
}

fn finishing() -> ApiError {
    ApiError::new(409, "CONFLICT", "this page is finishing already")
}

// ---------------------------------------------------------------- requests

/// `POST /account/requests`: hold a request and answer where its page is. No session; the
/// package, `returnTo`, keys and sign-up policy are judged up front.
pub async fn create(
    State(node): State<Arc<Node>>,
    body: Bytes,
) -> Result<Json<AccountRequestMade>, ApiError> {
    if body.len() > MAX_ACCOUNT_BODY_BYTES {
        return Err(ApiError::new(413, "TOO_LARGE", "account request too large"));
    }
    let body: AccountRequestBody = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    if body.package.is_empty()
        || body.package.len() > calimero_bundle::archive::MAX_PACKAGE_NAME_BYTES
    {
        return Err(ApiError::bad_request("BAD_REQUEST", "not a package name"));
    }
    check_holder_key(&body.holder_key)
        .map_err(|why| ApiError::bad_request("BAD_HOLDER_KEY", why))?;
    let seal_key = seal_key(&body.seal_key)?;
    if body
        .invite
        .as_ref()
        .is_some_and(|i| i.len() > MAX_INVITE_TOKEN_BYTES)
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "invite token too long",
        ));
    }
    let name = body.name.unwrap_or_default();
    crate::api::account_name_fits(&name)?;
    if body.mode == Mode::SignIn && (body.invite.is_some() || !name.is_empty()) {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "a sign-in takes no invite or name",
        ));
    }
    let opens = crate::api::opens_for(&node, body.opens, true).await?;
    let known = |node: &Node| node.sys(|s| s.packages.records.contains_key(&body.package));
    if !known(&node) {
        let _caught_up = node.sys_fresh().await;
        if !known(&node) {
            return Err(ApiError::not_found("no such package"));
        }
    }
    // A registered origin binds the session to it as well (`SessionClaims::origin`).
    let (return_to, from) =
        crate::consent_page::package_return_to(&node, &body.package, &body.return_to).await?;
    let deployment = deployment_of(&node, &body.package, &from, body.deployment)?;
    if body.mode == Mode::SignUp {
        crate::api::refuse_sign_up(&node, body.invite.as_deref(), None).await?;
    }
    let (app_name, publisher) =
        crate::consent_page::package_names(&node, None, &body.package).await;
    let now = now_secs();
    let expires_at = now + ACCOUNT_REQUEST_TTL;
    let id = node.account_requests.insert(
        node.config.node_id,
        AccountRequest {
            opens,
            mode: body.mode,
            from,
            holder: body.holder_key,
            seal_key,
            return_to,
            deployment,
            invite: body.invite,
            name,
            app_name,
            publisher,
            expires_at,
            challenge: None,
            finishing: false,
            signed_up: None,
            admitted: false,
        },
        now,
    )?;
    let url = Url::parse(&node.config.public_url)
        .and_then(|base| base.join(&format!("account/{id}")))
        .map_err(|e| ApiError::internal(&format!("this node's public URL: {e}")))?;
    Ok(Json(AccountRequestMade {
        request_id: id,
        url: url.into(),
        expires_at,
    }))
}

/// What opening a request's app needs of it, wherever the request is held: its app's page, the
/// app's holder key and the key the answer is sealed to.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Opening {
    package: String,
    return_to: String,
    holder: String,
    seal_key: Vec<u8>,
}

/// The sign-in request `id` this node holds, gone from it: a request opens one session, on the
/// page or by [`open_app`]. A sign-up's is refused, and stays.
pub fn take_opening(node: &Node, id: &str) -> Result<Opening, ApiError> {
    let now = now_secs();
    if node.account_requests.get(id, now)?.mode != Mode::SignIn {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "only a sign-in request is opened by a session",
        ));
    }
    let r = node.account_requests.take(id, now)?;
    if let Some(challenge) = &r.challenge {
        crate::api::drop_pending(node, challenge);
    }
    Ok(Opening {
        package: r.from.package,
        return_to: r.return_to.into(),
        holder: r.holder,
        seal_key: r.seal_key,
    })
}

/// `POST /account/requests/{request}/open`: a session whose passkey approved the request's app
/// opens it, with no page and no passkey ([`crate::api::open_app_session`]). The app's session
/// is sealed to the app's key, so the page that asks never reads it.
///
/// Spec: [Sessions that open other apps](https://calimero-network.github.io/core/protocol/identities/#sessions-that-open-other-apps)
pub async fn open_app(
    State(node): State<Arc<Node>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<AccountRequestOpened>, ApiError> {
    if body.len() > MAX_ACCOUNT_BODY_BYTES {
        return Err(ApiError::new(413, "TOO_LARGE", "account request too large"));
    }
    let body: OpenBody = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    if !is_request_id(&id) {
        return Err(unknown_request());
    }
    // The node a request's id names holds it, as a ceremony's does.
    let held_by = id
        .split_once('.')
        .and_then(|(n, _)| n.parse::<u64>().ok())
        .ok_or_else(unknown_request)?;
    let o = if held_by == node.config.node_id {
        take_opening(&node, &id)?
    } else {
        let addr = node
            .sys(|s| s.replica_node(&held_by).map(|n| n.addr.clone()))
            .ok_or_else(unknown_request)?;
        let v = node
            .peer_post(&addr, "internal/account/take", &json!({ "id": id }))
            .await
            .map_err(|e| match e.downcast::<ApiError>() {
                Ok(api) => api,
                Err(e) => ApiError::unavailable(&format!(
                    "the node that holds this request did not answer: {e}"
                )),
            })?;
        serde_json::from_value(v).map_err(|e| ApiError::internal(&e.to_string()))?
    };
    // Judged here again: the origin may have gone since the request was made.
    let (return_to, from) =
        crate::consent_page::package_return_to(&node, &o.package, &o.return_to).await?;
    let page = PageBinding {
        from,
        holder: o.holder,
        opens: BTreeSet::new(),
    };
    let answer = crate::api::open_app_session(
        &node,
        &body.refresh_token,
        body.holder_proof.as_ref(),
        &page,
    )
    .await?;
    let redirect = handoff(
        &node,
        &id,
        &Handoff {
            package: &page.from.package,
            mode: Mode::SignIn,
            seal_key: &o.seal_key,
            return_to: &return_to,
        },
        &answer,
    )?;
    Ok(Json(AccountRequestOpened { redirect }))
}

/// The deployment a request comes through: the one whose host `from` is, and a deployment it
/// names must be that one; on any other of the package's origins, the one it names, which must
/// offer `package`, so one app's page never speaks for another app's deployment.
fn deployment_of(
    node: &Node,
    package: &str,
    from: &AppOrigin,
    named: Option<String>,
) -> Result<Option<String>, ApiError> {
    let refused = || {
        ApiError::bad_request(
            "DEPLOYMENT_NOT_FOR_PACKAGE",
            "the deployment is not the one this origin serves, or offers no release of the app",
        )
    };
    if named
        .as_ref()
        .is_some_and(|d| d.len() > MAX_DEPLOYMENT_ID_BYTES)
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "deployment id too long",
        ));
    }
    let hosted = node
        .sys(|s| node.app_origin_site_in(s, &from.origin))
        .and_then(|site| site.deployment);
    match (hosted, named) {
        (Some(h), Some(n)) if h != n => Err(refused()),
        (Some(h), _) => Ok(Some(h)),
        (None, Some(n)) => {
            let offers = node.sys(|s| {
                s.deployments
                    .records
                    .get(&n)
                    .is_some_and(|d| d.apps.values().any(|o| o.package == package))
            });
            if offers {
                Ok(Some(n))
            } else {
                Err(refused())
            }
        }
        (None, None) => Ok(None),
    }
}

/// A seal key: base64url of an uncompressed P-256 point, one ECDH takes.
fn seal_key(raw: &str) -> Result<Vec<u8>, ApiError> {
    let bad = || {
        ApiError::bad_request(
            "BAD_SEAL_KEY",
            "the seal key is not an uncompressed P-256 public key",
        )
    };
    if raw.len() > 2 * SEAL_KEY_BYTES {
        return Err(bad());
    }
    let key = from_b64url(raw).map_err(|_| bad())?;
    if key.len() != SEAL_KEY_BYTES || key.first() != Some(&4) {
        return Err(bad());
    }
    // A point off the curve is refused here, not when the session is already open.
    let rng = ring::rand::SystemRandom::new();
    let ours = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| ApiError::internal("no key"))?;
    agreement::agree_ephemeral(
        ours,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &key),
        |_| (),
    )
    .map_err(|_| bad())?;
    Ok(key)
}

// ---------------------------------------------------------------- the sign-up gate

/// The sign-up gate a request's sign-up goes through first: its deployment's, for a sign-up
/// through one that names a gate.
fn gate_of(node: &Node, r: &AccountRequest) -> Option<SignUpGate> {
    if r.mode != Mode::SignUp {
        return None;
    }
    let d = r.deployment.as_deref()?;
    node.sys(|s| s.deployments.deployment_gates.get(d).cloned())
}

/// Where the page sends the person for request `id`: the gate's URL with the request, its
/// deployment and the page to come back to, so the gate signs for this request alone.
fn gate_url(
    node: &Node,
    id: &str,
    deployment: &str,
    gate: &SignUpGate,
) -> Result<String, ApiError> {
    let back = Url::parse(&node.config.public_url)
        .and_then(|base| base.join(&format!("account/{id}")))
        .map_err(|e| ApiError::internal(&format!("this node's public URL: {e}")))?;
    let mut url = Url::parse(&gate.url)
        .map_err(|e| ApiError::internal(&format!("the deployment's gate URL: {e}")))?;
    let _q = url
        .query_pairs_mut()
        .append_pair(GATE_REQUEST_PARAM, id)
        .append_pair(GATE_DEPLOYMENT_PARAM, deployment)
        .append_pair(GATE_RETURN_PARAM, back.as_str());
    Ok(url.into())
}

/// What the gate sent the person back with: when it lapses, and its signature over
/// [`admission_message`] for the request.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdmissionBody {
    expires_at: u64,
    signature: String,
}

fn admission_required(why: &str, gate: Option<String>) -> ApiError {
    let e = ApiError::new(403, "ADMISSION_REQUIRED", why);
    match gate {
        Some(url) => e.with_details(json!({ "gate": url })),
        None => e,
    }
}

/// Check an admission for request `id`'s sign-up through `deployment`, at `now`: signed by the
/// deployment's gate key over this request, not expired, and lasting no longer than
/// [`MAX_ADMISSION_SECS`] (and the clock skew a holder proof is allowed).
fn check_admission(
    deployment: &str,
    id: &str,
    gate: &SignUpGate,
    a: &AdmissionBody,
    now: u64,
) -> Result<(), ApiError> {
    if a.signature.len() > MAX_ADMISSION_SIGNATURE_BYTES {
        return Err(admission_required("a malformed admission", None));
    }
    if a.expires_at <= now {
        return Err(admission_required(
            "the admission has expired: pass the gate again",
            None,
        ));
    }
    let longest = now
        .saturating_add(MAX_ADMISSION_SECS)
        .saturating_add(HOLDER_PROOF_SKEW_SECS);
    if a.expires_at > longest {
        return Err(admission_required(
            "an admission lasts at most 15 minutes",
            None,
        ));
    }
    let message = admission_message(deployment, id, a.expires_at);
    verify_admission_signature(&gate.key, &message, &a.signature)
        .map_err(|why| admission_required(why, None))
}

/// Judge request `id`'s sign-up by its deployment's gate before a passkey is made: none, or
/// admitted already, goes on; an admission presented is checked and kept; else `403
/// ADMISSION_REQUIRED` naming where the gate is.
fn admit(
    node: &Node,
    id: &str,
    r: &AccountRequest,
    admission: Option<&AdmissionBody>,
) -> Result<(), ApiError> {
    let Some(gate) = gate_of(node, r) else {
        return Ok(());
    };
    if r.admitted {
        return Ok(());
    }
    let deployment = r.deployment.as_deref().unwrap_or_default();
    let Some(a) = admission else {
        return Err(admission_required(
            "this deployment takes new accounts through its gate first",
            Some(gate_url(node, id, deployment, &gate)?),
        ));
    };
    let now = now_secs();
    check_admission(deployment, id, &gate, a, now)?;
    node.account_requests.admitted(id, now)
}

// ---------------------------------------------------------------- sealing

/// `plain` sealed to `to` as the served-page handoff seals: `base64url(epk ‖ iv ‖ ciphertext)`,
/// ECDH P-256, HKDF-SHA256 under [`SEAL_INFO`], AES-256-GCM with `state` as additional data.
pub fn seal(to: &[u8], state: &str, plain: &[u8]) -> Result<String, ApiError> {
    let failed = || ApiError::internal("could not seal the answer");
    let rng = ring::rand::SystemRandom::new();
    let ours = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| failed())?;
    let epk = ours.compute_public_key().map_err(|_| failed())?;
    let key = agreement::agree_ephemeral(
        ours,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, to),
        |shared| {
            let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &[]).extract(shared);
            let info = [SEAL_INFO.as_bytes()];
            let okm = prk.expand(&info, &aead::AES_256_GCM).map_err(|_| ())?;
            Ok::<_, ()>(aead::UnboundKey::from(okm))
        },
    )
    .map_err(|_| failed())?
    .map_err(|()| failed())?;
    let iv = random::<12>();
    let mut sealed = plain.to_vec();
    aead::LessSafeKey::new(key)
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(iv),
            aead::Aad::from(state.as_bytes()),
            &mut sealed,
        )
        .map_err(|_| failed())?;
    let mut out = Vec::with_capacity(epk.as_ref().len() + iv.len() + sealed.len());
    out.extend_from_slice(epk.as_ref());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&sealed);
    Ok(b64url(&out))
}

/// What a client does with the box `sealed` for `state`: the served-page handoff's opening,
/// under [`SEAL_INFO`].
#[cfg(any(test, feature = "testing"))]
pub fn open(ours: agreement::EphemeralPrivateKey, state: &str, sealed: &str) -> Option<Vec<u8>> {
    let bytes = from_b64url(sealed).ok()?;
    let (epk, rest) = bytes.split_at(SEAL_KEY_BYTES);
    let (iv, ct) = rest.split_at(12);
    let key = agreement::agree_ephemeral(
        ours,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, epk),
        |shared| {
            let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &[]).extract(shared);
            let info = [SEAL_INFO.as_bytes()];
            let okm = prk.expand(&info, &aead::AES_256_GCM).ok()?;
            Some(aead::UnboundKey::from(okm))
        },
    )
    .ok()??;
    let mut ct = ct.to_vec();
    let plain = aead::LessSafeKey::new(key)
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(iv).ok()?,
            aead::Aad::from(state.as_bytes()),
            &mut ct,
        )
        .ok()?;
    Some(plain.to_vec())
}

/// `return_to` with `fragment`, which no server sees: where the person goes.
fn back(return_to: &Url, fragment: &str) -> String {
    let mut u = return_to.clone();
    u.set_fragment(Some(fragment));
    u.into()
}

/// What a session is handed to an app by: its package, the key it is sealed to and its page.
struct Handoff<'a> {
    package: &'a str,
    mode: Mode,
    seal_key: &'a [u8],
    return_to: &'a Url,
}

/// The session `answer` (as `/auth/passkey/*` answers it) sealed for the app, on the address the
/// person goes to with it.
fn handoff(node: &Node, id: &str, to: &Handoff<'_>, answer: &Value) -> Result<String, ApiError> {
    let plain = json!({
        "v": SEALED_VERSION,
        "accountId": answer["accountId"],
        "sessionToken": answer["sessionToken"],
        "expiresAt": answer["expiresAt"],
        "refreshToken": answer["refreshToken"],
        "nodeUrl": node.config.public_url.trim_end_matches('/'),
        "nodes": node.api_origins(),
        "package": to.package,
        "mode": to.mode,
    });
    let sealed = seal(to.seal_key, id, plain.to_string().as_bytes())?;
    Ok(back(to.return_to, &format!("state={id}&box={sealed}")))
}

// ---------------------------------------------------------------- the page

enum PageRoute {
    Page,
    Model,
    Begin,
    Finish,
    Cancel,
    Setup(SetupStep),
}

/// A step of the setup after a sign-up ([`setup`]).
#[derive(Clone, Copy)]
enum SetupStep {
    Change(Change),
    Done,
}

/// A change to the account a page acts for, approved with its passkey: the setup after a
/// sign-up and the account screens ([`manage`]) make the same ones.
#[derive(Clone, Copy)]
enum Change {
    Recovery,
    PasskeyBegin,
    PasskeyFinish,
}

/// Outside the sealed channel and CORS: the page, its model and its posts. Everything else
/// goes on to the node's routes.
pub async fn layer(State(node): State<Arc<Node>>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let (get, post) = (
        req.method() == Method::GET || req.method() == Method::HEAD,
        req.method() == Method::POST,
    );
    if path == "/account" && get {
        return manage::page();
    }
    let Some(rest) = path.strip_prefix("/account/") else {
        return next.run(req).await;
    };
    let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if id == "manage" && post && !tail.is_empty() {
        let step = tail.to_owned();
        return match page_post(&node, req, MAX_ACCOUNT_BODY_BYTES).await {
            Err(e) => answered(Err(e)),
            Ok(body) => manage::post(&node, &step, &body).await,
        };
    }
    let route = match tail {
        "" if get => PageRoute::Page,
        "model" if get => PageRoute::Model,
        "begin" if post => PageRoute::Begin,
        "finish" if post => PageRoute::Finish,
        "cancel" if post => PageRoute::Cancel,
        "setup/recovery" if post => PageRoute::Setup(SetupStep::Change(Change::Recovery)),
        "setup/passkey/begin" if post => PageRoute::Setup(SetupStep::Change(Change::PasskeyBegin)),
        "setup/passkey/finish" if post => {
            PageRoute::Setup(SetupStep::Change(Change::PasskeyFinish))
        }
        "setup/done" if post => PageRoute::Setup(SetupStep::Done),
        _ => return next.run(req).await,
    };
    if !is_request_id(id) {
        return next.run(req).await;
    }
    let id = id.to_owned();
    let answer = match route {
        PageRoute::Page => return page(&node, &id),
        PageRoute::Model => model(&node, &id),
        PageRoute::Begin | PageRoute::Finish | PageRoute::Cancel | PageRoute::Setup(_) => {
            match page_post(&node, req, MAX_ACCOUNT_BODY_BYTES).await {
                Err(e) => Err(e),
                Ok(body) => match route {
                    PageRoute::Begin => begin(&node, &id, &body).await,
                    PageRoute::Finish => finish(&node, &id, &body).await,
                    PageRoute::Setup(step) => setup(&node, &id, step, &body).await,
                    _ => cancel(&node, &id),
                },
            }
        }
    };
    answered(answer)
}

/// The page itself: static, the same bytes for every request; it reads the model with a
/// script. A 404 for an unknown, used or expired request.
fn page(node: &Node, id: &str) -> Response {
    serve_page(node.account_requests.get(id, now_secs()).is_ok(), &PAGE)
}

/// What the page shows: which app sent the person, the cluster, and what is asked.
fn model(node: &Node, id: &str) -> Result<Value, ApiError> {
    let r = node.account_requests.get(id, now_secs())?;
    let gate = match (gate_of(node, &r), r.deployment.as_deref()) {
        (Some(g), Some(d)) => Some(json!({
            "url": gate_url(node, id, d, &g)?,
            "admitted": r.admitted,
        })),
        _ => None,
    };
    Ok(json!({
        "gate": gate,
        "requestId": id,
        "mode": r.mode,
        "app": {
            "package": r.from.package,
            "name": r.app_name,
            "publisher": r.publisher,
            "returnOrigin": r.return_to.origin().ascii_serialization(),
            "deployment": r.deployment,
        },
        "cluster": node.config.cluster,
        "rpId": node.config.rp_id,
        "name": r.name,
        "invited": r.invite.is_some(),
        "expiresAt": r.expires_at,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BeginBody {
    /// The name the person chose on the page, for a sign-up.
    #[serde(default)]
    name: Option<String>,
    /// The admission the deployment's gate sent the person back with, for a sign-up through a
    /// deployment that names a gate.
    #[serde(default)]
    admission: Option<AdmissionBody>,
}

/// `POST /account/{id}/begin`: the passkey ceremony's options, under the cluster's rp-id.
async fn begin(node: &Node, id: &str, body: &[u8]) -> Result<Value, ApiError> {
    let body: BeginBody = if body.is_empty() {
        BeginBody {
            name: None,
            admission: None,
        }
    } else {
        serde_json::from_slice(body)
            .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?
    };
    let r = node.account_requests.get(id, now_secs())?;
    let begun = match r.mode {
        Mode::SignUp => {
            // The gate first: no passkey is made for a sign-up it has not admitted.
            admit(node, id, &r, body.admission.as_ref())?;
            let name = body.name.unwrap_or(r.name);
            crate::api::account_page_register_begin(node, name, r.invite.as_deref()).await?
        }
        Mode::SignIn => {
            crate::api::account_page_login_begin(node, r.holder.clone(), r.opens.clone()).await?
        }
    };
    let challenge = begun["challengeId"]
        .as_str()
        .ok_or_else(|| ApiError::internal("a ceremony without its challenge"))?;
    match node
        .account_requests
        .began(id, challenge.to_owned(), now_secs())
    {
        Ok(superseded) => {
            if let Some(old) = superseded {
                crate::api::drop_pending(node, &old);
            }
            Ok(begun)
        }
        Err(e) => {
            crate::api::drop_pending(node, challenge);
            Err(e)
        }
    }
}

/// `POST /account/{id}/finish`: a sign-up (its `412` confirmation on the same page) or a
/// sign-in. Once the session opens it is sealed for the app and the request is gone.
async fn finish(node: &Node, id: &str, body: &[u8]) -> Result<Value, ApiError> {
    let body: Value = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    // The challenge the finish below spends: a sign-up's confirmation names its own, a
    // sign-in reads `challengeId` alone, so the one checked is the one spent.
    let mode = node.account_requests.get(id, now_secs())?.mode;
    let confirm = match mode {
        Mode::SignUp => body["confirm"]["challengeId"].as_str(),
        Mode::SignIn => None,
    };
    let challenge = confirm
        .or_else(|| body["challengeId"].as_str())
        .ok_or_else(|| ApiError::bad_request("BAD_REQUEST", "name the ceremony's challengeId"))?
        .to_owned();
    let mut held = node.account_requests.finish(id, &challenge, now_secs())?;
    let r = held.request.clone();
    // A gate named after the begin is judged here too: the account is never made without it.
    if !r.admitted {
        if let (Some(gate), Some(d)) = (gate_of(node, &r), r.deployment.as_deref()) {
            crate::api::drop_pending(node, &challenge);
            node.account_requests.unfinished(id, None, now_secs());
            held.settle();
            return Err(admission_required(
                "this deployment takes new accounts through its gate first",
                Some(gate_url(node, id, d, &gate)?),
            ));
        }
    }
    let page = r.binding();
    let opened = match r.mode {
        Mode::SignUp => {
            crate::api::account_page_register_finish(node, body, r.invite.as_deref(), &page).await
        }
        Mode::SignIn => crate::api::account_page_login_finish(node, body, &page).await,
    };
    let answer = match opened {
        Ok(answer) => answer,
        Err(e) => {
            // A sign-up's registration answers its confirmation's challenge: the next finish.
            let next = (e.code == "CONFIRM_REQUIRED")
                .then(|| e.details["challengeId"].as_str().map(str::to_owned))
                .flatten();
            if next.is_none() {
                // Refused before it was spent, perhaps: the page begins again.
                crate::api::drop_pending(node, &challenge);
            }
            node.account_requests.unfinished(id, next, now_secs());
            held.settle();
            return Err(e);
        }
    };
    let redirect = handoff(
        node,
        id,
        &Handoff {
            package: &r.from.package,
            mode: r.mode,
            seal_key: &r.seal_key,
            return_to: &r.return_to,
        },
        &answer,
    )?;
    if r.mode == Mode::SignIn {
        node.account_requests.done(id, now_secs());
        held.settle();
        return Ok(json!({ "redirect": redirect }));
    }
    // A new account: the page offers its setup before it hands back, with a key only the
    // page holds (the app knows the request's id, never this).
    let account = answer["accountId"]
        .as_str()
        .ok_or_else(|| ApiError::internal("a sign-up without its account"))?
        .to_owned();
    let key = random::<32>();
    let now = now_secs();
    node.account_requests
        .signed_up(id, account, &key, redirect.clone(), now);
    held.settle();
    Ok(json!({
        "redirect": redirect,
        "setup": { "key": b64url(&key), "expiresAt": now + ACCOUNT_REQUEST_TTL },
    }))
}

// ---------------------------------------------------------------- setup after a sign-up

/// What a setup post carries: the page's setup key, and the call's own fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetupBody {
    setup_key: String,
    #[serde(flatten)]
    rest: serde_json::Map<String, Value>,
}

/// `POST /account/{id}/setup/{step}`: a sign-up's recovery code or second passkey, approved
/// with the passkey just made as on the consent page; `done` ends the request.
async fn setup(node: &Node, id: &str, step: SetupStep, body: &[u8]) -> Result<Value, ApiError> {
    let body: SetupBody = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let done = node
        .account_requests
        .setup(id, &body.setup_key, now_secs())?;
    let p = crate::consent_page::page_principal(node, &done.account, None);
    match step {
        SetupStep::Change(change) => self::change(node, &p, change, body.rest).await,
        SetupStep::Done => {
            node.account_requests.done(id, now_secs());
            Ok(json!({ "redirect": done.redirect }))
        }
    }
}

/// `change` for `p`'s account, with the call's own fields `rest`.
async fn change(
    node: &Node,
    p: &Principal,
    change: Change,
    rest: serde_json::Map<String, Value>,
) -> Result<Value, ApiError> {
    match change {
        Change::Recovery => crate::api::set_recovery_code(node, p, confirm_of(&rest)?).await,
        Change::PasskeyBegin => crate::api::account_page_add_passkey_begin(node, p).await,
        Change::PasskeyFinish => {
            crate::api::account_page_add_passkey_finish(node, p, Value::Object(rest)).await
        }
    }
}

/// A call's `confirm` (a passkey's answer to the node's `412`), when it carries one.
fn confirm_of<T: serde::de::DeserializeOwned>(
    rest: &serde_json::Map<String, Value>,
) -> Result<Option<T>, ApiError> {
    match rest.get("confirm") {
        None | Some(Value::Null) => Ok(None),
        Some(c) => serde_json::from_value(c.clone())
            .map(Some)
            .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string())),
    }
}

/// `POST /account/{id}/cancel`: the person goes back to the app with nothing.
fn cancel(node: &Node, id: &str) -> Result<Value, ApiError> {
    let r = node.account_requests.take(id, now_secs())?;
    if let Some(challenge) = &r.challenge {
        crate::api::drop_pending(node, challenge);
    }
    Ok(json!({ "redirect": back(&r.return_to, &format!("state={id}&cancelled=1")) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> (agreement::EphemeralPrivateKey, Vec<u8>) {
        let rng = ring::rand::SystemRandom::new();
        let k = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let public = k.compute_public_key().unwrap().as_ref().to_vec();
        (k, public)
    }

    /// A box opens with the key it was sealed to and its `state`, and with nothing else.
    #[test]
    fn a_sealed_answer_opens_only_with_its_key_and_state() {
        let (ours, public) = key();
        let sealed = seal(&public, "1.abc", b"{\"v\":1}").unwrap();
        assert_eq!(
            open(ours, "1.abc", &sealed).as_deref(),
            Some(&b"{\"v\":1}"[..])
        );

        let (ours, public) = key();
        let sealed = seal(&public, "1.abc", b"secret").unwrap();
        assert_eq!(open(ours, "1.other", &sealed), None, "another state");
        let (other, _) = key();
        assert_eq!(open(other, "1.abc", &sealed), None, "another key");
    }

    fn request(expires_at: u64) -> AccountRequest {
        AccountRequest {
            opens: BTreeSet::new(),
            mode: Mode::SignIn,
            from: AppOrigin {
                package: "com.example.app".into(),
                origin: "https://app.example".into(),
                rp_id: None,
                registration: String::new(),
                site: String::new(),
                earlier_sites: Vec::new(),
            },
            holder: String::new(),
            seal_key: Vec::new(),
            return_to: Url::parse("https://app.example/").unwrap(),
            deployment: None,
            invite: None,
            name: String::new(),
            app_name: None,
            publisher: None,
            expires_at,
            challenge: None,
            finishing: false,
            signed_up: None,
            admitted: false,
        }
    }

    /// A node full of account requests (no session makes one) still takes a new one: the
    /// request closest to lapsing makes room, never one whose finish is under way.
    #[test]
    fn a_full_node_takes_a_new_account_request() {
        let requests = AccountRequests::default();
        let now = 1_000;
        let first = requests.insert(1, request(now + 10), now).unwrap();
        for _ in 1..MAX_ACCOUNT_REQUESTS {
            let _id = requests.insert(1, request(now + 600), now).unwrap();
        }
        let _r = requests.began(&first, "c".into(), now).unwrap();
        let _r = requests.finish(&first, "c", now).unwrap();

        let fresh = requests.insert(1, request(now + 600), now).unwrap();
        assert!(requests.get(&fresh, now).is_ok());
        assert!(requests.get(&first, now).is_ok(), "its finish is under way");
        assert_eq!(requests.open(now).len(), MAX_ACCOUNT_REQUESTS);
    }

    /// A finish that ends unsettled lets its request go: else the page can never begin again.
    #[test]
    fn a_finish_that_goes_away_lets_its_request_go() {
        let requests = AccountRequests::default();
        let now = now_secs();
        let id = requests.insert(1, request(now + 600), now).unwrap();
        let _r = requests.began(&id, "c".into(), now).unwrap();
        drop(requests.finish(&id, "c", now).unwrap());
        assert!(requests.began(&id, "d".into(), now).is_ok());
    }

    /// A seal key must be a point on P-256, uncompressed.
    #[test]
    fn a_seal_key_off_the_curve_is_refused() {
        let (_k, public) = key();
        assert!(seal_key(&b64url(&public)).is_ok());
        let mut off = public;
        off[64] ^= 1;
        assert_eq!(seal_key(&b64url(&off)).unwrap_err().code, "BAD_SEAL_KEY");
        assert_eq!(
            seal_key(&b64url(&[2; 33])).unwrap_err().code,
            "BAD_SEAL_KEY"
        );
    }

    /// A signature past its length is refused as malformed, before any key is tried; one at
    /// the bound goes on to the key and fails there.
    #[test]
    fn an_admission_signature_past_its_length_is_malformed() {
        let (key, _) = crate::proof::sign_admission(&[7; 32], "", "", 0);
        let gate = SignUpGate {
            url: "https://gate.example/".into(),
            key,
        };
        let long = |n: usize| AdmissionBody {
            expires_at: 100,
            signature: "A".repeat(n),
        };
        let why = |n| {
            check_admission("d", "1.abc", &gate, &long(n), 50)
                .unwrap_err()
                .message
        };
        assert!(why(MAX_ADMISSION_SIGNATURE_BYTES + 1).contains("a malformed admission"));
        assert!(why(MAX_ADMISSION_SIGNATURE_BYTES).contains("not signed with"));
    }
}
