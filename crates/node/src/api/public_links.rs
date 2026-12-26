//! Public links (`/apps/{app}/public-links`) and the anonymous visitors they let in: a link of
//! one instance whose token, with a visitor's own Ed25519 key, calls that instance's
//! `#[app::public]` methods as `Caller::Visitor`, whatever its access. Nothing about a visitor
//! is logged; a link is kept under its token's public key (`proof::public_link_key`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers read `api.rs`'s items, as every area does"
)]
use super::*;
use crate::types::{LinkGrant, PublicLink};

/// What starts a visitor's bearer credential: `vis1.<link token>.<visitor key>.<at>.<sig>`.
pub(super) const VISITOR_PREFIX: &str = "vis1.";
/// The longest visitor credential read (a token, a key, a time and a signature).
const MAX_VISITOR_CREDENTIAL_BYTES: usize = 512;
/// Link and visitor pairs whose bucket one node keeps at once.
const MAX_TRACKED_VISITORS: usize = 16_384;
/// `429`: a visitor called through a link more often than its `ratePerMinute`.
const TOO_MANY_VISITS: &str = "TOO_MANY_VISITS";
/// `403`: a visitor's credential on a route that is not one of its instance's public methods.
pub(super) const VISITOR_ONLY: &str = "VISITOR_ONLY";

/// A token bucket per (link, visitor key): the link's `ratePerMinute` tokens, refilled evenly
/// over a minute. In memory, per node.
#[derive(Default)]
pub struct VisitorLimits(Mutex<HashMap<(String, String), (f64, Instant)>>);

impl VisitorLimits {
    /// Takes a token from the visitor's bucket of `link`; false when it is empty, or the node
    /// tracks too many visitors to start another.
    fn take(&self, link: &str, key: &str, per_minute: u32) -> bool {
        self.take_n(link, key, per_minute, 1)
    }

    /// Takes `n` tokens (at most the bucket's size) from the visitor's bucket of `link`, or none
    /// when it holds fewer; false then, or when the node tracks too many visitors to start
    /// another.
    fn take_n(&self, link: &str, key: &str, per_minute: u32, n: u32) -> bool {
        let rate = f64::from(per_minute.max(1));
        let n = f64::from(n.max(1)).min(rate);
        let now = Instant::now();
        let mut buckets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let refill = |(tokens, at): &(f64, Instant)| {
            (tokens + now.duration_since(*at).as_secs_f64() * rate / 60.0).min(rate)
        };
        let id = (link.to_owned(), key.to_owned());
        if buckets.len() >= MAX_TRACKED_VISITORS && !buckets.contains_key(&id) {
            buckets.retain(|_, b| b.1.elapsed().as_secs() < 60);
            if buckets.len() >= MAX_TRACKED_VISITORS {
                return false;
            }
        }
        let bucket = buckets.entry(id).or_insert((rate, now));
        let tokens = refill(bucket);
        if tokens < n {
            *bucket = (tokens, now);
            return false;
        }
        *bucket = (tokens - n, now);
        true
    }
}

/// The visitor a `vis1.` credential names, checked: the visitor signed the proof over the link,
/// its key and a time near now, and then, on fresh system state (the request's read-index
/// round, which a credential whose signature does not hold never costs), the link exists. Who the link admits, and to
/// which method, is [`visitor_gate`]'s.
pub(super) async fn visitor(node: &Node, rest: &str) -> Result<Principal, ApiError> {
    if rest.len() > MAX_VISITOR_CREDENTIAL_BYTES {
        return Err(ApiError::unauthenticated("malformed visitor credential"));
    }
    let mut parts = rest.split('.');
    let (Some(token), Some(key), Some(at), Some(signature), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(ApiError::unauthenticated("malformed visitor credential"));
    };
    let at: u64 = at
        .parse()
        .map_err(|_| ApiError::unauthenticated("malformed visitor credential"))?;
    let link = crate::proof::public_link_key(token);
    crate::proof::verify_visitor(&link, key, at, signature, now_secs())
        .map_err(ApiError::unauthenticated)?;
    // Only a credential whose signature holds costs a read-index round.
    let (sys_index, _caught_up) = node.sys_fresh_index().await;
    if !node.sys(|s| s.public_link(&link).is_some()) {
        return Err(ApiError::unauthenticated(crate::system::PUBLIC_LINK_GONE));
    }
    Ok(Principal {
        caller: Caller::Visitor {
            link,
            key: key.to_owned(),
        },
        session: None,
        api_key: None,
        issuer_release: None,
        consent_page: false,
        sys_index,
        joint_member: None,
    })
}

/// What a visitor may do on `app`: call or view `method`, a method of the instance its link
/// is of, while the link admits visitors (fresh state: not revoked or expired, the cluster
/// version brings public links, the organization allows them), within the link's rate. The
/// ABI's `public` flag is judged where the call runs (`node::abi_check`). Any other route or
/// app answers as to a stranger.
pub(super) async fn visitor_gate(
    node: &Node,
    p: &Principal,
    app: &crate::types::AppRecord,
    method: &str,
) -> Result<(), ApiError> {
    let Caller::Visitor { link, key } = &p.caller else {
        return Ok(());
    };
    if method == crate::api::EVENTS_GATE {
        return visitor_events_gate(node, link, key, app).await;
    }
    if method == "*" || crate::node::reserved_method(method) {
        return Err(ApiError::new(
            403,
            VISITOR_ONLY,
            "a visitor through a public link calls only the instance's public methods",
        ));
    }
    let rate = admitting_link(node, link, app)?;
    take_visit(node, link, key, rate)
}

/// What a visitor may do on `app`'s presence routes: as [`visitor_gate`] admits a call (its
/// link's instance, the link admitting visitors on fresh state), while the release `app` runs
/// declares `visitors.presence` (`403 VISITOR_ONLY` otherwise, as on any other route) and the
/// logged cluster version brings `visitorPresence` (`409 FEATURE_NOT_ACTIVE`), within the link's
/// rate: each request takes a token, as a call does
/// ([Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors)).
pub(super) async fn visitor_presence_gate(
    node: &Node,
    p: &Principal,
    app: &crate::types::AppRecord,
) -> Result<(), ApiError> {
    let Caller::Visitor { link, key } = &p.caller else {
        return Ok(());
    };
    let rate = admitting_link(node, link, app)?;
    if !open_to_visitors(node, &app.app_id, |v| v.presence).await {
        return Err(ApiError::new(
            403,
            VISITOR_ONLY,
            "this instance's release does not let visitors use presence",
        ));
    }
    node.require_logged(crate::system::cluster_version::Feature::VisitorPresence)?;
    take_visit(node, link, key, rate)
}

/// Whether a visitor of `link` is still admitted to `app_id`'s presence, on fresh system state
/// ([`crate::api::still_admitted`] for a member): its link still admits visitors to that
/// instance, whose release still lets them use presence. False ends its presence stream.
pub(super) async fn visitor_still_present(node: &Node, link: &str, app_id: &str) -> bool {
    node.sys_caught_up().await
        && node.sys(|s| {
            s.public_link_admits(link, now_secs())
                .is_some_and(|(a, _)| a.app_id == app_id)
        })
        && open_to_visitors(node, app_id, |v| v.presence).await
}

/// What a visitor may do on `app`'s `/events` stream ([`crate::api::EVENTS_GATE`]): as
/// [`visitor_gate`] admits a call, while the release `app` runs declares `visitors.events`
/// (`403 VISITOR_ONLY` otherwise) and the logged cluster version brings `visitorEvents`
/// (`409 FEATURE_NOT_ACTIVE`), taking one token of the link's rate as the stream opens. The
/// stream judges the link again with every batch (`Principal::admitted_on`)
/// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)).
async fn visitor_events_gate(
    node: &Node,
    link: &str,
    key: &str,
    app: &crate::types::AppRecord,
) -> Result<(), ApiError> {
    let rate = admitting_link(node, link, app)?;
    if !open_to_visitors(node, &app.app_id, |v| v.events).await {
        return Err(ApiError::new(
            403,
            VISITOR_ONLY,
            "this instance's release does not let visitors hear its events",
        ));
    }
    node.require_logged(crate::system::cluster_version::Feature::VisitorEvents)?;
    take_visit(node, link, key, rate)
}

/// What a visitor's byte body to `method` of `app` must pass before any of it is stored, after
/// [`visitor_gate`] admitted the call: the method takes visitors' bodies in the release the
/// app runs (`403 FORBIDDEN`, as any caller who may send no body), the release declares
/// `visitors.bodies` (`403 VISITOR_ONLY`), the logged cluster version brings `visitorBodies`
/// (`409 FEATURE_NOT_ACTIVE`), the link allows bodies (`maxBodyBytes`, `403 FORBIDDEN` when 0),
/// the body fits both the method's and the link's largest (`413 TOO_LARGE`), and the visitor's
/// bucket of the link holds one more token per started MiB, at most what a full bucket holds
/// beside the call's token (`429 TOO_MANY_VISITS`). The link's
/// budget of bodies no call kept is the leader's, under [`crate::component::link_uploader`]
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
pub(super) async fn visitor_body_gate(
    node: &Node,
    (link, key): (&str, &str),
    app: &crate::types::AppRecord,
    method: Option<&calimero_app_host::MethodAbi>,
    size: u64,
) -> Result<(), ApiError> {
    let Some(method_max) = method.and_then(|m| m.visitor_body) else {
        return Err(ApiError::forbidden(
            "this method takes no request body from a visitor",
        ));
    };
    if !open_to_visitors(node, &app.app_id, |v| v.bodies).await {
        return Err(ApiError::new(
            403,
            VISITOR_ONLY,
            "this instance's release takes no request body from a visitor",
        ));
    }
    node.require_logged(crate::system::cluster_version::Feature::VisitorBodies)?;
    let admitted = node.sys(|s| {
        s.public_link_admits(link, now_secs())
            .filter(|(a, _)| a.app_id == app.app_id)
            .map(|(_, l)| (l.max_body_bytes, l.rate_per_minute))
    });
    let Some((link_max, rate)) = admitted else {
        return Err(ApiError::unauthenticated(
            "this public link no longer admits visitors",
        ));
    };
    if link_max == 0 {
        return Err(ApiError::forbidden(
            "this public link takes no request body from a visitor",
        ));
    }
    if size > method_max.min(link_max) {
        return Err(crate::node::part_too_large());
    }
    // At most what a full bucket holds beside the token the call took, so a body larger than
    // the bucket waits for a full one rather than being refused for good.
    let weight = u32::try_from(size.div_ceil(BODY_TOKEN_BYTES))
        .unwrap_or(u32::MAX)
        .min(rate.max(1) - 1);
    if weight > 0 && !node.api_limits.visitors().take_n(link, key, rate, weight) {
        return Err(ApiError::new(
            429,
            TOO_MANY_VISITS,
            "too many bytes through this link: wait a minute",
        ));
    }
    Ok(())
}

/// The bytes of a visitor's body that cost one more token of its link's rate.
const BODY_TOKEN_BYTES: u64 = 1 << 20;

/// Whether the release `app_id` runs declares, in its signed manifest's `visitors`, what
/// `declared` reads (`presence`, `events`, `bodies`); an instance of a raw bundle, or whose
/// release cannot be read, declares nothing.
async fn open_to_visitors(
    node: &Node,
    app_id: &str,
    declared: impl Fn(&calimero_bundle::BundleVisitors) -> bool,
) -> bool {
    let release = node.sys(|s| {
        let r = s.apps.records.get(app_id)?.release.clone()?;
        let v = s
            .packages
            .records
            .get(&r.package)?
            .versions
            .get(&r.version)?;
        Some((r.package, v.clone()))
    });
    let Some((package, v)) = release else {
        return false;
    };
    crate::consent_page::declared_visitors(node, &package, &v)
        .await
        .ok()
        .flatten()
        .is_some_and(|v| declared(&v))
}

/// The rate of `link`, on fresh state, when it admits visitors to `app`.
fn admitting_link(node: &Node, link: &str, app: &crate::types::AppRecord) -> Result<u32, ApiError> {
    let admitted = node.sys(|s| {
        s.public_link_admits(link, now_secs())
            .map(|(a, l)| (a.app_id.clone(), l.rate_per_minute))
    });
    let Some((of, rate)) = admitted else {
        return Err(ApiError::unauthenticated(
            "this public link no longer admits visitors",
        ));
    };
    if of != app.app_id {
        return Err(ApiError::not_found("no such app"));
    }
    Ok(rate)
}

/// A token from the visitor `key`'s bucket of `link`, at `rate` a minute.
fn take_visit(node: &Node, link: &str, key: &str, rate: u32) -> Result<(), ApiError> {
    if !node.api_limits.visitors().take(link, key, rate) {
        return Err(ApiError::new(
            429,
            TOO_MANY_VISITS,
            "too many calls through this link: wait a minute",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(test, derive(utoipa::ToSchema))]
pub(crate) struct PublicLinkBody {
    /// A name its managers know it by.
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    pub(crate) label: Option<String>,
    /// When it stops admitting visitors (Unix seconds); none: until revoked.
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    pub(crate) expires_at: Option<u64>,
    /// Calls one visitor may make through it a minute (default 60, at most 600).
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    pub(crate) rate_per_minute: Option<u32>,
    /// The largest byte body one visitor's call may send through it (default 0: none; at most
    /// 16 MiB); more than 0 needs a cluster version that brings `visitorBodies`.
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    pub(crate) max_body_bytes: Option<u64>,
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    pub(crate) confirm: Option<ConfirmBody>,
}

/// `POST /apps/{app}/public-links/{link}`: the link's new allowance of visitors' bodies.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(test, derive(utoipa::ToSchema))]
pub(crate) struct PublicLinkBodiesBody {
    /// The largest byte body one visitor's call may send through it; 0: none (at most 16 MiB).
    pub(crate) max_body_bytes: u64,
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    pub(crate) confirm: Option<ConfirmBody>,
}

/// A link as its list shows it: its key and terms, never a token.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(utoipa::ToSchema))]
pub(super) struct LinkView {
    link: String,
    #[cfg_attr(test, schema(required = true))]
    label: Option<String>,
    #[cfg_attr(test, schema(required = true))]
    expires_at: Option<u64>,
    expired: bool,
    rate_per_minute: u32,
    max_body_bytes: u64,
    created_by: String,
    created_at: u64,
}

impl LinkView {
    fn of(l: &LinkGrant, now: u64) -> Self {
        Self {
            link: l.link.clone(),
            label: l.label.clone(),
            expires_at: l.expires_at,
            expired: l.expires_at.is_some_and(|at| at <= now),
            rate_per_minute: l.rate_per_minute,
            max_body_bytes: l.max_body_bytes,
            created_by: l.created_by.clone(),
            created_at: l.created_at,
        }
    }
}

/// `GET /apps/{app}/public-links`.
#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema))]
pub(super) struct PublicLinks {
    items: Vec<LinkView>,
    #[cfg_attr(test, schema(required = true))]
    next: Option<String>,
}

/// `DELETE /apps/{app}/public-links/{link}`: `{}`.
#[derive(Serialize)]
#[cfg_attr(test, derive(utoipa::ToSchema))]
pub(crate) struct Done {}

/// `POST /apps/{app}/public-links`: the link's key and, this once, its token.
#[derive(Serialize, Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema))]
pub(crate) struct PublicLinkMade {
    pub(crate) link: String,
    pub(crate) token: String,
}

/// Make a public link of an instance: whoever may change its access, with their passkey over
/// the link's key and terms (`412` first). The token is answered once; the log keeps only its
/// public key.
#[cfg_attr(test, utoipa::path(
    post,
    path = "/apps/{app}/public-links",
    params(("app" = String, Path)),
    request_body = PublicLinkBody,
    responses((status = 200, description = "OK", body = PublicLinkMade)),
))]
pub(super) async fn public_link_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<PublicLinkBody>,
) -> ApiResult<Json<PublicLinkMade>> {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    create_public_link(&node, &p, app_id, body).await
}

/// Who may make a public link of `app_id`, judged as [`public_link_create`] judges it, before
/// anything is asked of the person.
pub(crate) async fn may_create_public_link(
    node: &Node,
    actor: &str,
    app_id: &str,
) -> ApiResult<crate::types::AppRecord> {
    let app = node.app(app_id).await?;
    let org = node.org_of(&app.org);
    node.sys(|s| {
        if !s.may_reach(&app, Some(actor), org.as_ref()) {
            return Err(ApiError::not_found("no such app"));
        }
        if !s.manages_grants(&app, actor, org.as_ref()) {
            return Err(ApiError::forbidden(
                "only whoever may change the instance's access makes its public links",
            ));
        }
        if !org.as_ref().is_some_and(|o| o.allow_public_links) {
            return Err(ApiError::new(
                409,
                "PUBLIC_LINKS_OFF",
                crate::system::PUBLIC_LINKS_OFF,
            ));
        }
        Ok(())
    })?;
    Ok(app)
}

/// The terms of a new link as [`public_link_create`] takes them, judged at `now`: its rate a
/// minute (the default when none is asked), or why they are refused. The consent page asks it
/// before the sheet, so nobody approves terms the route would refuse.
pub(crate) fn public_link_terms(
    label: Option<&str>,
    expires_at: Option<u64>,
    rate_per_minute: Option<u32>,
    now: u64,
) -> ApiResult<u32> {
    use crate::system::{
        DEFAULT_PUBLIC_LINK_RATE, MAX_PUBLIC_LINK_LABEL_CHARS, MAX_PUBLIC_LINK_RATE,
    };
    let rate = rate_per_minute.unwrap_or(DEFAULT_PUBLIC_LINK_RATE);
    if rate == 0 || rate > MAX_PUBLIC_LINK_RATE {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("ratePerMinute is 1 to {MAX_PUBLIC_LINK_RATE}"),
        ));
    }
    if label.is_some_and(|l| {
        l.chars().count() > MAX_PUBLIC_LINK_LABEL_CHARS || l.chars().any(crate::system::hidden_char)
    }) {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("a label is one line of at most {MAX_PUBLIC_LINK_LABEL_CHARS} characters"),
        ));
    }
    if expires_at.is_some_and(|at| at <= now) {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "expiresAt is in the past",
        ));
    }
    Ok(rate)
}

/// A link's `maxBodyBytes` as the routes take it: at most 16 MiB.
fn link_body_terms(max_body_bytes: u64) -> ApiResult<u64> {
    if max_body_bytes > crate::system::MAX_PUBLIC_LINK_BODY_BYTES {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "maxBodyBytes is at most 16777216 (16 MiB)",
        ));
    }
    Ok(max_body_bytes)
}

/// A new link's `maxBodyBytes` (absent: 0) as `POST /apps/{app}/public-links` and the consent
/// page's `createPublicLink` take it: at most 16 MiB (`400`), and above 0 only once the logged
/// cluster version brings `visitorBodies` (`409 FEATURE_NOT_ACTIVE`), refused before the passkey
/// is asked for, as `sys_write` would refuse the entry
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
pub(crate) fn public_link_body_terms(node: &Node, max_body_bytes: Option<u64>) -> ApiResult<u64> {
    let max_body_bytes = link_body_terms(max_body_bytes.unwrap_or(0))?;
    if max_body_bytes > 0 {
        node.require_logged(crate::system::cluster_version::Feature::VisitorBodies)?;
    }
    Ok(max_body_bytes)
}

/// [`public_link_create`] for principal `p`, the API's and the consent page's.
pub(crate) async fn create_public_link(
    node: &Node,
    p: &Principal,
    app_id: String,
    body: PublicLinkBody,
) -> ApiResult<Json<PublicLinkMade>> {
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let _app = may_create_public_link(node, &actor, &app_id).await?;
    let now = now_secs();
    let rate = public_link_terms(
        body.label.as_deref(),
        body.expires_at,
        body.rate_per_minute,
        now,
    )?;
    let max_body_bytes = public_link_body_terms(node, body.max_body_bytes)?;
    let token = format!("pl_{}", b64url(&random::<32>()));
    let link = PublicLink {
        app: app_id.clone(),
        label: body.label,
        expires_at: body.expires_at,
        rate_per_minute: rate,
        max_body_bytes,
        created_by: actor.clone(),
        created_at: now,
    };
    let args = crate::system::public_link_args(&crate::proof::public_link_key(&token), &link);
    let c = consent_minted(
        node,
        p,
        &app_id,
        "__create_public_link",
        &args,
        Some(json!(token)),
        body.confirm,
    )
    .await?;
    // The retry records the link the approval names, minted by the first request.
    let token = c
        .carry
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_request("WRONG_CHALLENGE", "not a public link approval"))?;
    let link_key = crate::proof::public_link_key(&token);
    if crate::system::public_link_args(&link_key, &link) != c.args {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "the approval was for a different call",
        ));
    }
    let _ok = node
        .sys_write(&SystemCmd::CreatePublicLink {
            link_key: link_key.clone(),
            link,
            actor,
            consent: c.consent,
        })
        .await?;
    Ok(Json(PublicLinkMade {
        link: link_key,
        token,
    }))
}

/// The instance's public links, for whoever may change its access: keys and terms, never a
/// token. `404` to anyone else.
#[cfg_attr(test, utoipa::path(
    get,
    path = "/apps/{app}/public-links",
    params(("app" = String, Path), ("cursor" = Option<String>, Query), ("limit" = Option<u64>, Query)),
    responses((status = 200, description = "OK", body = PublicLinks)),
))]
pub(super) async fn public_link_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<PublicLinks>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let app_id = node.canonical_app_id(&app_id);
    let p = signed_in(&node, &headers).await?;
    let actor = p.account()?;
    node.sys_fresh_from(p.sys_index).await;
    let app = node.app(&app_id).await?;
    p.within(&node, &app)?;
    let now = now_secs();
    let org = node.org_of(&app.org);
    node.sys(|s| {
        if !s.may_reach(&app, Some(&actor), org.as_ref())
            || !s.manages_grants(&app, &actor, org.as_ref())
        {
            return Err(ApiError::not_found("no such app"));
        }
        let mut links: Vec<LinkView> = app
            .access
            .links()
            .into_iter()
            .map(|l| LinkView::of(l, now))
            .collect();
        links.sort_by(|a, b| a.link.cmp(&b.link));
        let (items, next) =
            crate::report::page_of(links, after.as_deref(), limit, |l| l.link.clone());
        Ok(Json(PublicLinks { items, next }))
    })
}

/// Revoke a public link: its creator or whoever may change the instance's access, with their
/// passkey (`412` first). It admits nobody from the next request.
#[cfg_attr(test, utoipa::path(
    delete,
    path = "/apps/{app}/public-links/{link}",
    params(("app" = String, Path), ("link" = String, Path)),
    request_body(content = Option<ConfirmOnlyBody>),
    responses((status = 200, description = "OK", body = Done)),
))]
pub(super) async fn public_link_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, link)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult<Json<Done>> {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    revoke_public_link(&node, &p, app_id, link, body.and_then(|Json(b)| b.confirm)).await
}

/// Whether `actor` may revoke `link` of `app_id`: its creator, or whoever may change the
/// instance's access.
pub(crate) async fn may_revoke_public_link(
    node: &Node,
    actor: &str,
    app_id: &str,
    link: &str,
) -> ApiResult<crate::types::AppRecord> {
    let app = node.app(app_id).await?;
    let org = node.org_of(&app.org);
    let visible = node.sys(|s| {
        app.access
            .link(link)
            .is_some_and(|l| l.created_by == actor || s.manages_grants(&app, actor, org.as_ref()))
    });
    if !visible {
        return Err(ApiError::not_found(crate::system::PUBLIC_LINK_GONE));
    }
    Ok(app)
}

/// [`public_link_revoke`] for principal `p`, the API's and the consent page's.
pub(crate) async fn revoke_public_link(
    node: &Node,
    p: &Principal,
    app_id: String,
    link: String,
    confirm: Option<ConfirmBody>,
) -> ApiResult<Json<Done>> {
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let _app = may_revoke_public_link(node, &actor, &app_id, &link).await?;
    let args = json!({ "linkKey": link });
    let consent = consent(node, p, &app_id, "__revoke_public_link", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::RevokePublicLink {
            app_id,
            link_key: link,
            actor,
            consent,
        })
        .await?;
    Ok(Json(Done {}))
}

/// Set the largest byte body a public link's visitor may send (`maxBodyBytes`, 0: none):
/// whoever may change the instance's access, with their passkey (`412` first), once the
/// cluster version brings `visitorBodies`
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
#[cfg_attr(test, utoipa::path(
    post,
    path = "/apps/{app}/public-links/{link}",
    params(("app" = String, Path), ("link" = String, Path)),
    request_body = PublicLinkBodiesBody,
    responses((status = 200, description = "OK", body = Done)),
))]
pub(super) async fn public_link_bodies(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, link)): Path<(String, String)>,
    Json(body): Json<PublicLinkBodiesBody>,
) -> ApiResult<Json<Done>> {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let max_body_bytes = link_body_terms(body.max_body_bytes)?;
    let app = node.app(&app_id).await?;
    let org = node.org_of(&app.org);
    node.sys(|s| {
        if !s.may_reach(&app, Some(&actor), org.as_ref()) || app.access.link(&link).is_none() {
            return Err(ApiError::not_found(crate::system::PUBLIC_LINK_GONE));
        }
        if !s.manages_grants(&app, &actor, org.as_ref()) {
            return Err(ApiError::forbidden(
                "only whoever may change the instance's access sets what its public links take",
            ));
        }
        Ok(())
    })?;
    node.require_logged(crate::system::cluster_version::Feature::VisitorBodies)?;
    let args = crate::system::public_link_bodies_args(&link, max_body_bytes);
    let consent = consent(
        &node,
        &p,
        &app_id,
        "__set_public_link_bodies",
        &args,
        body.confirm,
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::SetPublicLinkBodies {
            app_id,
            link_key: link,
            max_body_bytes,
            actor,
            consent,
        })
        .await?;
    Ok(Json(Done {}))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route(
            "/apps/{app}/public-links",
            post(public_link_create).get(public_link_list),
        )
        .route(
            "/apps/{app}/public-links/{link}",
            delete(public_link_revoke).post(public_link_bodies),
        )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{LinkGrant, LinkView, PublicLinkMade};

    /// The typed answers write the bytes the `json!` they replaced wrote, key order included,
    /// with `maxBodyBytes` added beside the rate.
    #[test]
    fn the_typed_link_answers_write_what_they_wrote_before() {
        let with: LinkGrant = serde_json::from_value(json!({
            "link": "k1", "label": "Team page", "expiresAt": 100,
            "ratePerMinute": 60, "createdBy": "alice", "createdAt": 7
        }))
        .expect("a link");
        let without: LinkGrant = serde_json::from_value(json!({
            "link": "k2", "ratePerMinute": 5, "createdBy": "bob", "createdAt": 8
        }))
        .expect("a link");
        for (l, now) in [(&with, 99), (&with, 100), (&without, 1)] {
            // The answer as `link_json` built it before.
            let before = json!({
                "link": l.link,
                "label": l.label,
                "expiresAt": l.expires_at,
                "expired": l.expires_at.is_some_and(|at| at <= now),
                "ratePerMinute": l.rate_per_minute,
                "maxBodyBytes": l.max_body_bytes,
                "createdBy": l.created_by,
                "createdAt": l.created_at,
            });
            assert_eq!(
                serde_json::to_string(&LinkView::of(l, now)).expect("serializes"),
                serde_json::to_string(&before).expect("serializes"),
            );
        }
        let made = PublicLinkMade {
            link: "k1".to_owned(),
            token: "pl_t".to_owned(),
        };
        assert_eq!(
            serde_json::to_string(&made).expect("serializes"),
            r#"{"link":"k1","token":"pl_t"}"#
        );
        assert_eq!(
            serde_json::to_string(&super::Done {}).expect("serializes"),
            "{}"
        );
    }
}
