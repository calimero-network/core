//! The API's routes for passkey sign-up and sign-in, sessions, the account, aliases and API keys.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use crate::types::{AccountChange, PendingChange};

/// The most confirm calls one API key's consent approves with it (`then`).
const MAX_KEY_FOLLOW_UPS: usize = 4;
/// The most bytes those calls take as JSON, so the key's entry and each call's stay small.
const MAX_KEY_FOLLOW_UP_BYTES: usize = 64 * 1024;
/// What a follow-up's arguments write for the key being made: `key:<its id>`.
const KEY_PLACEHOLDER: &str = "key:$key";
/// The longest account name a sign-up takes, in characters: a sign-up's
/// ceremony holds it until its challenge expires, so it is bounded before
/// anything is held (`account_name_fits`).
pub const MAX_ACCOUNT_NAME_CHARS: usize = 64;
/// The largest request body a passkey ceremony's route (`/auth/passkey/*`)
/// takes: a name, an origin, an invite and a registration or assertion fit in
/// a few KiB.
pub const MAX_PASSKEY_CEREMONY_BYTES: usize = 64 * 1024;
/// The most step-ups one sign-in's passkey approves with it (`login/begin { then }`).
const MAX_SIGN_IN_FOLLOW_UPS: usize = 4;
/// The most packages one session may open ([`RefreshRecord::opens`]).
const MAX_OPENED_PACKAGES: usize = 32;
/// The bytes of each follow-up's salt.
const FOLLOW_UP_SALT_BYTES: usize = 16;
/// How often a follow-up whose outcome is unknown (a 5xx) is sent again under its key.
const MAX_FOLLOW_UP_TRIES: usize = 3;
/// The wait before sending such a follow-up again.
const FOLLOW_UP_RETRY_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// A sign-in's session: its refresh token logged with the sign-in's
/// assertion, then the session token.
async fn new_session(
    node: &Node,
    account: &str,
    passkey: &str,
    from: Option<AppOrigin>,
    new: NewSession,
    consent: Value,
    then: Vec<crate::types::SignInFollowUp>,
) -> ApiResult<Json<SessionAnswer>> {
    let origin = from.as_ref().and_then(AppOrigin::registered);
    let registration = from
        .as_ref()
        .map(|a| a.registration.clone())
        .unwrap_or_default();
    let app = from.map(|a| a.package);
    if let (Some(package), Some(origin)) = (&app, &origin) {
        info!(%package, %origin, "a session opened on a registered origin");
    }
    let token = session_token_for(
        node,
        account,
        passkey,
        app.clone(),
        origin.clone(),
        registration.clone(),
        &new,
    )?;
    let record = RefreshRecord {
        opened_at: now_secs(),
        ..new.record(account, passkey, app, origin, registration)
    };
    let _ok = node
        .sys_write(&SystemCmd::CreateRefresh {
            hash: new.hash(),
            record,
            consent,
            then,
        })
        .await?;
    Ok(session_answer(account, &token, &new))
}

/// The holder key a ceremony binds its session to ([`RefreshRecord::holder`]), checked before
/// the ceremony spends anything: `400 BAD_HOLDER_KEY` for a malformed one.
fn holder_for(key: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(key) = key else {
        return Ok(None);
    };
    crate::proof::check_holder_key(&key)
        .map_err(|why| ApiError::bad_request("BAD_HOLDER_KEY", why))?;
    Ok(Some(key))
}

#[derive(Deserialize)]
pub(super) struct RegisterBegin {
    #[serde(default)]
    name: String,
    /// The page's origin, for a registered origin's rp-id.
    #[serde(default)]
    origin: Option<String>,
    /// The invite the person signs up with (an organization invite token or
    /// a cluster sign-up invite token), checked here so a cluster whose
    /// sign-up is not open refuses before the passkey ceremony; the finish
    /// carries it again.
    #[serde(default)]
    invite: Option<String>,
    /// The deployment the person signs up through: its setting is judged here and again where the
    /// account applies. The finish carries it again.
    #[serde(default)]
    deployment: Option<String>,
}

/// What a sign-in begins with: the page's origin, when it is a registered
/// one (its rp-id differs from the cluster's).
// Open to other fields: clients sent arbitrary bodies here before it took any.
#[derive(Deserialize, Default)]
pub(super) struct LoginBegin {
    #[serde(default)]
    origin: Option<String>,
    /// The holder key to bind the session to ([`RefreshRecord::holder`]): a browser's
    /// non-extractable P-256 key, base64url of its raw public point. The challenge states
    /// it, so the passkey signs the binding.
    #[serde(default, rename = "holderKey")]
    holder_key: Option<String>,
    /// Step-ups the sign-in's passkey approves with it, run once the session opens.
    #[serde(default)]
    then: Vec<crate::types::SignInFollowUp>,
    /// The packages the session may open in the same browser without the passkey again
    /// ([`RefreshRecord::opens`]); it must be bound to a holder key.
    #[serde(default)]
    opens: BTreeSet<String>,
}

/// The packages a ceremony asks its session to open, checked before the ceremony spends
/// anything: at most [`MAX_OPENED_PACKAGES`] names, for a session bound to a holder key alone.
/// Whether each is its publisher's is judged when it is opened ([`open_app_session`]).
pub(crate) async fn opens_for(
    node: &Node,
    opens: BTreeSet<String>,
    held: bool,
) -> Result<BTreeSet<String>, ApiError> {
    if opens.is_empty() {
        return Ok(opens);
    }
    let bad = |why| Err(ApiError::bad_request("BAD_OPENS", why));
    if !held {
        return bad("only a session bound to a holder key opens other apps");
    }
    if opens.len() > MAX_OPENED_PACKAGES {
        return bad("a session opens at most 32 packages");
    }
    if opens
        .iter()
        .any(|p| p.is_empty() || p.len() > calimero_bundle::archive::MAX_PACKAGE_NAME_BYTES)
    {
        return bad("not a package name");
    }
    node.require_features(&[crate::system::cluster_version::Feature::OpenApps])
        .await?;
    Ok(opens)
}

/// The rp-id a ceremony begun on `origin` uses: the cluster's for its own
/// origins and the frontends it serves (and when no origin is named), a
/// registered origin's own; any other origin is refused, `403
/// ORIGIN_NOT_REGISTERED`.
async fn begin_rp_id(node: &Node, origin: Option<&str>) -> Result<String, ApiError> {
    let cluster = node.config.rp_id.clone();
    let Some(origin) = origin else {
        return Ok(cluster);
    };
    // The cluster's own origins, and the nodes' own (a page a node serves).
    if node
        .config
        .origins
        .iter()
        .any(|o| o.trim_end_matches('/') == origin)
        || node.api_origins().iter().any(|o| o == origin)
    {
        return Ok(cluster);
    }
    let mut found = app_origin(node, origin);
    if found.is_none() {
        // Registered through another node a moment ago, perhaps.
        crate::node::require_caught_up(node.sys_fresh().await)?;
        found = app_origin(node, origin);
    }
    found.map(|a| a.rp_id.unwrap_or(cluster)).ok_or_else(|| {
        ApiError::new(
            403,
            "ORIGIN_NOT_REGISTERED",
            "this origin is not one of the cluster's, nor registered for an app",
        )
    })
}

/// Refuse a sign-up the cluster's policy would refuse (`403
/// SIGN_UP_REFUSED`), or this node's sign-up rate (`429 RATE_LIMITED`,
/// [`super::SignUpLimit`]), before a challenge is made or spent. A refusal is
/// judged again on fresh state, so a replica behind a policy change or a new
/// invite does not refuse what the log would take; `apply` decides in the end.
/// A sign-up through `deployment` is judged by its setting too, unless an invite let it in, once the
/// cluster version brings it.
pub(crate) async fn refuse_sign_up(
    node: &Node,
    invite: Option<&str>,
    deployment: Option<&str>,
) -> Result<(), ApiError> {
    if deployment.is_some() {
        node.require_features(&[crate::system::cluster_version::Feature::DeploymentSignUp])
            .await?;
    }
    refuse_by_policy(node, invite, deployment).await?;
    // An invite the policy took admits on its own: the deployment's setting judges only a
    // sign-up without one.
    let Some(deployment) = deployment.filter(|_| invite.is_none()) else {
        return Ok(());
    };
    // On root's state, where deployments and their counts are, at the time the sign-up will be logged with.
    let now = command_time(node);
    let through = |node: &Node| {
        node.sys(|s| s.admits_through(Some(deployment), crate::system::Admission::Open, now))
    };
    if through(node).is_ok() {
        return Ok(());
    }
    crate::node::require_caught_up(node.sys_fresh().await)?;
    through(node).map_err(crate::node::rejected)
}

/// Why a sign-up from a page of the cluster's own names no deployment.
const DEPLOYMENT_FROM_ITS_APP: &str =
    "a sign-up names a deployment only from a page of an app the deployment offers";

/// Refuse (`403 SIGN_UP_REFUSED`) a sign-up naming `deployment` from a page whose passkey site is `site`
/// unless it offers that site's package; a page with no site (the cluster's own) names none.
pub(crate) async fn refuse_deployment_for_site(
    node: &Node,
    deployment: Option<&str>,
    site: Option<&str>,
) -> Result<(), ApiError> {
    let Some(id) = deployment else {
        return Ok(());
    };
    let Some(site) = site else {
        return Err(crate::node::rejected(crate::system::Rejection::sign_up(
            DEPLOYMENT_FROM_ITS_APP,
        )));
    };
    let judge = |node: &Node| node.sys(|s| s.deployment_offered_to(Some(id), Some(site)));
    if judge(node).is_ok() {
        return Ok(());
    }
    // An offer made through another node a moment ago, perhaps.
    crate::node::require_caught_up(node.sys_fresh().await)?;
    judge(node).map_err(crate::node::rejected)
}

/// [`refuse_sign_up`] by the cluster's sign-up policy and the node's sign-up rate.
async fn refuse_by_policy(
    node: &Node,
    invite: Option<&str>,
    deployment: Option<&str>,
) -> Result<(), ApiError> {
    node.api_limits.sign_ups().check(Instant::now())?;
    let key = invite.map(crate::proof::invite_key);
    let now = command_time(node);
    let judge = |s: &SystemState| {
        s.admits_key(key.as_deref().map(|k| (k, now)), deployment)
            .map(|_| ())
    };
    // An organization invite on its tenant group is judged
    // there, where its uses and expiry are: root knows only that it exists.
    let on_tenant = |node: &Node| {
        let org = key
            .as_deref()
            .and_then(|k| node.sys(|s| s.orgs.invite_org.get(k).cloned()))?;
        Some(node.sys_org(&org, |s| {
            s.orgs
                .invites
                .get(key.as_deref().unwrap_or_default())
                .map_or(
                    Err(crate::system::Rejection::sign_up(
                        "this invite was used up, revoked or never existed",
                    )),
                    |_| judge(s),
                )
        }))
    };
    let judged = |node: &Node| on_tenant(node).unwrap_or_else(|| node.sys(judge));
    let elsewhere = || {
        let k = key.as_deref()?;
        let org = node.sys(|s| s.orgs.invite_org.get(k).cloned())?;
        node.reads_org_remotely(&org).then_some((org, k))
    };
    let mut asked = elsewhere();
    if asked.is_none() {
        if judged(node).is_ok() {
            return Ok(());
        }
        crate::node::require_caught_up(node.sys_fresh().await)?;
        asked = elsewhere();
    }
    // An invite of an organization this node holds no copy of is asked of the organization's
    // leader, from a round begun after the request arrived: its uses and expiry as they stand,
    // then root's policy (`internal/org-read`).
    if let Some((org, k)) = asked {
        let gone = || {
            crate::node::rejected(crate::system::Rejection::sign_up(
                "this invite was used up, revoked or never existed",
            ))
        };
        let invite = node
            .invite_from_leader(&org, k)
            .await
            .ok_or_else(|| ApiError::unavailable("the invite's organization did not answer"))?
            .ok_or_else(gone)?;
        if invite.expires_at <= now || invite.uses_left == 0 {
            return Err(crate::node::rejected(crate::system::Rejection::sign_up(
                "the invite has expired",
            )));
        }
        let caught_up = node.sys_fresh().await;
        return node.sys(judge).or_else(|refused| {
            crate::node::require_caught_up(caught_up)?;
            Err(crate::node::rejected(refused))
        });
    }
    // Root's round does not cover the organization's tenant group, where the invite lives
    // ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)):
    // an invite made through another node a moment ago must not read as gone on a replica
    // that has not applied it yet.
    if let Some(org) = key
        .as_deref()
        .and_then(|k| node.sys(|s| s.orgs.invite_org.get(k).cloned()))
    {
        crate::node::require_caught_up(node.org_fresh(&org).await)?;
    }
    judged(node).map_err(crate::node::rejected)
}

/// Refuse an account name past [`MAX_ACCOUNT_NAME_CHARS`], `400
/// NAME_TOO_LONG`: judged before a ceremony holds it or the log is asked to
/// create the account.
pub(crate) fn account_name_fits(name: &str) -> Result<(), ApiError> {
    // A name past the limit in bytes is past it in characters too.
    if name.len() > 4 * MAX_ACCOUNT_NAME_CHARS || name.chars().count() > MAX_ACCOUNT_NAME_CHARS {
        return Err(ApiError::bad_request(
            "NAME_TOO_LONG",
            &format!("an account's name is at most {MAX_ACCOUNT_NAME_CHARS} characters"),
        ));
    }
    Ok(())
}

async fn register_begin(
    State(node): State<Arc<Node>>,
    sealed: Option<Extension<SealedSession>>,
    Json(body): Json<RegisterBegin>,
) -> ApiResult<Json<PasskeyChallenge>> {
    begin_registration(
        &node,
        body.name,
        body.origin.as_deref(),
        body.invite.as_deref(),
        body.deployment.as_deref(),
        sealed.map(|Extension(s)| s),
    )
    .await
    .map(Json)
}

/// A sign-up's creation options, begun on `origin` (none: the cluster's own pages).
async fn begin_registration(
    node: &Node,
    name: String,
    origin: Option<&str>,
    invite: Option<&str>,
    deployment: Option<&str>,
    sealed: Option<SealedSession>,
) -> Result<PasskeyChallenge, ApiError> {
    account_name_fits(&name)?;
    refuse_sign_up(node, invite, deployment).await?;
    let rp_id = begin_rp_id(node, origin).await?;
    // The page's origin, unverified here: judged early when named, and again on the finish
    // from the origin the passkey signs.
    if let Some(origin) = origin {
        let site = app_origin(node, origin).map(|a| a.site);
        refuse_deployment_for_site(node, deployment, site.as_deref()).await?;
    }
    let challenge = random::<32>();
    let user_id = random::<16>();
    let name = if name.is_empty() {
        "Calimero user".to_owned()
    } else {
        name
    };
    // `begin_rp_id` admitted the origin, on fresh state when it had to.
    let app = origin
        .and_then(|o| app_origin(node, o))
        .map(|a| passkeys::app_name(node, &a.package));
    let shown = passkeys::passkey_user_name(
        &name,
        &node.config.cluster,
        &passkeys::cluster_tag(node),
        app.as_deref(),
    );
    let id = put_pending(
        node,
        Pending::Register {
            challenge,
            name: name.clone(),
            expires: now_secs() + CHALLENGE_TTL,
        },
        sealed,
    )?;
    Ok(PasskeyChallenge {
        challenge_id: id,
        options: json!({
            "challenge": b64url(&challenge),
            "rp": { "id": rp_id, "name": "Calimero" },
            "user": { "id": b64url(&user_id), "name": shown, "displayName": shown },
            "pubKeyCredParams": [ { "type": "public-key", "alg": -7 }, { "type": "public-key", "alg": -8 } ],
            "timeout": 60000,
            "attestation": "none",
            "authenticatorSelection": { "residentKey": "required", "userVerification": "preferred" },
        }),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegisterFinish {
    challenge_id: String,
    registration: Registration,
    /// The invite the account is created with ([`RegisterBegin::invite`]),
    /// sent on the first finish and again on its `412` retry: the policy is
    /// judged before either spends its challenge, and the retry's node signs
    /// the redemption with the token's key.
    #[serde(default)]
    invite: Option<String>,
    /// The deployment the account is created through ([`RegisterBegin::deployment`]), sent on the
    /// first finish and its `412` retry.
    #[serde(default)]
    deployment: Option<String>,
    /// The retry after `412 CONFIRM_REQUIRED`: the new passkey's assertion
    /// over the account it creates.
    #[serde(default)]
    confirm: Option<ConfirmBody>,
    /// The holder key to bind the new account's first session to, on the first finish
    /// ([`LoginBegin::holder_key`]); the new passkey signs it with the account.
    #[serde(default)]
    holder_key: Option<String>,
}

/// The site a passkey made on `app`, a package's frontend, is held to (none: the cluster's own).
fn site_of(app: Option<&AppOrigin>) -> Result<Option<String>, ApiError> {
    let Some(app) = app else {
        return Ok(None);
    };
    Ok(Some(app.site.clone()))
}

async fn register_finish(
    State(node): State<Arc<Node>>,
    sealed: Option<Extension<SealedSession>>,
    Json(body): Json<RegisterFinish>,
) -> ApiResult<Json<SessionAnswer>> {
    finish_registration(&node, sealed.map(|Extension(s)| s), body, None)
        .await
        .map(Json)
}

/// A sign-up's finish and its `412` retry. On the account `page` the passkey is held to no
/// site and the session takes the page's binding.
async fn finish_registration(
    node: &Node,
    sealed: Option<SealedSession>,
    body: RegisterFinish,
    page: Option<&PageBinding>,
) -> Result<SessionAnswer, ApiError> {
    // A new account approves this node's release, so only a release the
    // operator did not approve (where it holds release approvals) refuses it:
    // decided before the challenge is spent, so the client can finish on
    // another node. An account no one holds yet stands for the new one.
    if !serves(node, "").await {
        return Err(wrong_node());
    }
    // Before a challenge is spent, on both halves: a person refused for a
    // missing or bad invite starts again with one.
    refuse_sign_up(node, body.invite.as_deref(), body.deployment.as_deref()).await?;
    if let Some(confirm) = body.confirm {
        return sign_up_confirmed(
            node,
            confirm,
            body.invite.as_deref(),
            body.deployment.as_deref(),
            page,
        )
        .await;
    }
    let holder = match page {
        Some(b) => Some(b.holder.clone()),
        None => holder_for(body.holder_key)?,
    };
    let Pending::Register {
        challenge, name, ..
    } = take_pending(node, &body.challenge_id).await?
    else {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not a registration challenge",
        ));
    };
    // Begun on a node that did not bound it, perhaps (`internal/challenge/take`).
    account_name_fits(&name)?;
    // A frontend's sign-up holds the passkey to its site; the account page's is the account's.
    let (made_on, relying) = match page {
        Some(_) => (None, account_page_rp(node)),
        None => {
            let app = claimed_app(node, &body.registration.client_data_json).await?;
            let relying = rp_with(rp(node), app.as_ref());
            (app, relying)
        }
    };
    let cred = verify_registration(&relying, &challenge, &body.registration)
        .map_err(|e| ApiError::bad_request("BAD_REGISTRATION", &e.to_string()))?;
    let site = site_of(made_on.as_ref())?;
    // From the origin the new passkey signed: the deployment named offers its app.
    refuse_deployment_for_site(node, body.deployment.as_deref(), site.as_deref()).await?;
    let passkey_sites = site
        .map(|site| (cred.id.clone(), site))
        .into_iter()
        .collect();
    let account = Account {
        account_id: typed_id::<32>(),
        name,
        created_at: command_time(node),
        passkeys: vec![cred.clone()],
        passkey_labels: std::collections::BTreeMap::new(),
        aliases: std::collections::BTreeMap::new(),
        // Set at apply, from the sign-up's time (`CreateAccount::at`).
        passkey_times: std::collections::BTreeMap::new(),
        passkey_sites,
        // In the account the new passkey signs: no node names another.
        deployment: body.deployment,
        joint: None,
    };
    // A registration carries no signature by the new key (attestation
    // `none`): the new passkey signs the account it creates, and the session
    // it opens, before the log takes it (412, then the retry).
    let session =
        NewSession::new(holder).opening(page.map(|b| b.opens.clone()).unwrap_or_default());
    // The new passkey belongs to the rp-id of the origin it was made on.
    let rp_id = made_on
        .as_ref()
        .and_then(|a| a.rp_id.clone())
        .unwrap_or_else(|| node.config.rp_id.clone());
    let bound = page.map(|b| b.from.clone()).or(made_on);
    let origin = bound.as_ref().and_then(AppOrigin::registered);
    let registration = bound
        .as_ref()
        .map(|a| a.registration.clone())
        .unwrap_or_default();
    let app = bound.map(|a| a.package);
    let grant = RefreshGrant {
        hash: session.hash(),
        record: session.record(
            &account.account_id,
            &cred.id,
            app.clone(),
            origin.clone(),
            registration.clone(),
        ),
    };
    let statement = crate::proof::Statement::new(
        &format!("account:{}", account.account_id),
        "__create_account",
        &crate::system::account_args(&account, Some(&grant)),
    );
    let signed = statement.challenge().map_err(ApiError::internal)?;
    let id = put_pending(
        node,
        Pending::SignUp {
            challenge: signed,
            expires: now_secs() + CHALLENGE_TTL,
            statement,
            account: Box::new(account),
            session,
            app,
            origin,
            registration,
        },
        sealed,
    )?;
    Err(confirm_required(
        "sign in with the new passkey to create the account",
        &id,
        &signed,
        &rp_id,
        std::slice::from_ref(&cred.id),
    ))
}

/// The sign-up's retry: the new passkey's assertion over the account, then
/// the account and its first session. `invite` (the same token the first
/// half carried) is redeemed for the account here, signed with its key;
/// `deployment` is the one the first half put in the account.
async fn sign_up_confirmed(
    node: &Node,
    confirm: ConfirmBody,
    invite: Option<&str>,
    deployment: Option<&str>,
    page: Option<&PageBinding>,
) -> Result<SessionAnswer, ApiError> {
    let Pending::SignUp {
        challenge,
        statement,
        account,
        session,
        app,
        origin,
        registration,
        ..
    } = take_pending(node, &confirm.challenge_id).await?
    else {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not a sign-up confirmation",
        ));
    };
    // The account the log is asked to create, whichever node held its ceremony.
    account_name_fits(&account.name)?;
    // Judged above by the deployment the retry names: the one the account was made through.
    if account.deployment.as_deref() != deployment {
        return Err(ApiError::bad_request(
            "WRONG_DEPLOYMENT",
            "confirm the sign-up through the deployment it began with",
        ));
    }
    let cred = account
        .passkeys
        .first()
        .ok_or_else(|| ApiError::internal("a sign-up without its passkey"))?;
    // Judged on the first half; again here, on state that may have moved since.
    refuse_deployment_for_site(
        node,
        deployment,
        account.passkey_sites.get(&cred.id).map(String::as_str),
    )
    .await?;
    let relying = if page.is_some() {
        // On the account page, as its registration was: the node's own origins.
        account_page_rp(node)
    } else {
        // From the origin the sign-up came from: the package's (the registered
        // origin itself, for one), or the cluster's.
        let from = claimed_app(node, &confirm.assertion.client_data_json)
            .await?
            .filter(|a| {
                app.as_deref() == Some(a.package.as_str())
                    && a.registered() == origin
                    && a.registration == registration
            });
        if origin.is_some() && from.is_none() {
            return Err(ApiError::unauthenticated(
                "confirm the sign-up on the origin it began on",
            ));
        }
        rp_with(rp(node), from.as_ref())
    };
    let _count = verify_assertion(&relying, &challenge, cred, &confirm.assertion)
        .map_err(|e| ApiError::unauthenticated(&e.to_string()))?;
    let account_id = account.account_id.clone();
    let passkey = cred.id.clone();
    let token = session_token_for(
        node,
        &account_id,
        &passkey,
        app.clone(),
        origin.clone(),
        registration.clone(),
        &session,
    )?;
    let consent = crate::proof::Consent {
        statement,
        assertion: confirm.assertion,
        // A sign-in: its activity entry comes from its session's opening.
        at: 0,
    };
    let now = command_time(node);
    // A sign-up makes no organization: an account's organizations are those it creates
    // (with an instance, or `POST /orgs`) or is invited to.
    // Spent once the new passkey has signed the account, whatever the log then answers.
    node.api_limits.sign_ups().take(Instant::now())?;
    let invite = invite.map(|token| crate::system::SignUpRedemption {
        invite_key: crate::proof::invite_key(token),
        now,
        signature: crate::proof::sign_invite_redeem(token, &account_id, now),
    });
    // An organization invite lives on its tenant group, where its uses are: spend one for
    // this account there first (the tenant registers it a member, from the account the entry
    // carries), and root admits the account only once its mirror of the organization holds
    // that member (`accounts::reserved_org`). One use admits one account, however many
    // sign-ups present the token at once.
    let mut spent = None;
    if let Some(r) = &invite {
        let org_of = || node.sys(|s| s.orgs.invite_org.get(&r.invite_key).cloned());
        let key = &r.invite_key;
        let on_root = || {
            node.sys(|s| s.sign_up.invites.contains_key(key) || s.orgs.invites.contains_key(key))
        };
        let mut org = org_of();
        if org.is_none() && !on_root() {
            crate::node::require_caught_up(node.sys_fresh().await)?;
            org = org_of();
        }
        if let Some(org) = org.filter(|_| !on_root()) {
            let _joined = node
                .sys_write(&SystemCmd::RedeemInvite {
                    invite_key: r.invite_key.clone(),
                    signature: r.signature.clone(),
                    account: account_id.clone(),
                    now,
                    org: Some(org.clone()),
                    redeemer: Some(account.clone()),
                })
                .await?;
            node.await_mirrored_member(&org, &account_id).await?;
            #[cfg(feature = "testing")]
            crate::testing::sign_up_redeemed(&node.config.public_url, &account.name).await;
            spent = Some((r.invite_key.clone(), org));
        }
    }
    let record = session.record(&account_id, &passkey, app, origin, registration);
    let _ok = node
        .sys_write(&SystemCmd::CreateAccount {
            account: *account,
            invite,
            refresh: Some(RefreshGrant {
                hash: session.hash(),
                record: record.clone(),
            }),
            consent: super::consent_value(&consent)?,
            at: now,
        })
        .await?;
    // The session the sign-up opened lives in its session group: put it there,
    // opened when the entry says (`accounts::stamp_sign_up_times`).
    node.put_session(
        &session.hash(),
        crate::types::RefreshRecord {
            opened_at: now,
            ..record
        },
    )
    .await?;
    // Root admitted the account by the use spent for it: the directory entry goes once the
    // invite has no use left and no other sign-up it admitted still waits for its account.
    if let Some((key, org)) = spent {
        node.unbind_after_request(&key, &org).await;
    }
    let Json(answer) = session_answer(&account_id, &token, &session);
    Ok(answer)
}

async fn login_begin(
    State(node): State<Arc<Node>>,
    sealed: Option<Extension<SealedSession>>,
    body: Option<Json<LoginBegin>>,
) -> ApiResult<Json<PasskeyChallenge>> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let holder = holder_for(body.holder_key)?;
    let then = sign_in_follow_ups(body.then)?;
    let opens = opens_for(&node, body.opens, holder.is_some()).await?;
    begin_login(
        &node,
        body.origin.as_deref(),
        holder,
        opens,
        then,
        sealed.map(|Extension(s)| s),
    )
    .await
    .map(Json)
}

/// A sign-in's challenge, begun on `origin` (none: the cluster's own pages), stating the
/// session it opens (bound to `holder` when given, able to open the packages `opens`) and the
/// step-ups `then` it approves.
async fn begin_login(
    node: &Node,
    origin: Option<&str>,
    holder: Option<String>,
    opens: BTreeSet<String>,
    then: Vec<crate::types::SignInFollowUp>,
    sealed: Option<SealedSession>,
) -> Result<PasskeyChallenge, ApiError> {
    let rp_id = begin_rp_id(node, origin).await?;
    // The challenge states the session the sign-in opens, so the log takes
    // its refresh token only with this assertion (`CreateRefresh`).
    let session = NewSession::new(holder).opening(opens);
    let statement = session.sign_in_statement(&then);
    let challenge = statement.challenge().map_err(ApiError::internal)?;
    // A step-up needs the user verified, and so does a sign-in that approves one.
    let verification = if then.is_empty() {
        "preferred"
    } else {
        "required"
    };
    let id = put_pending(
        node,
        Pending::Login {
            challenge,
            expires: now_secs() + CHALLENGE_TTL,
            statement,
            session,
            then,
        },
        sealed,
    )?;
    Ok(PasskeyChallenge {
        challenge_id: id,
        options: json!({ "challenge": b64url(&challenge), "rpId": rp_id, "userVerification": verification, "timeout": 60000 }),
    })
}

/// The step-ups a sign-in asks to approve, as its statement names them: an explicit prefix
/// list, and for `newOrg` the id of the organization the sign-in will make. The package is judged
/// once the caller is known.
fn sign_in_follow_ups(
    then: Vec<crate::types::SignInFollowUp>,
) -> Result<Vec<crate::types::SignInFollowUp>, ApiError> {
    if then.is_empty() {
        return Ok(then);
    }
    if then.len() > MAX_SIGN_IN_FOLLOW_UPS {
        return Err(bad_follow_up(&format!(
            "a sign-in approves at most {MAX_SIGN_IN_FOLLOW_UPS} follow-ups"
        )));
    }
    then.into_iter()
        .map(|f| {
            let crate::types::SignInFollowUp::ApproveOutbound {
                org,
                new_org,
                package,
                prefixes,
                replace,
            } = f;
            let org = match (&new_org, org.is_empty()) {
                (Some(name), true) => {
                    crate::system::org_name_fits(name).map_err(bad_follow_up)?;
                    typed_id::<16>()
                }
                (None, false) => org,
                _ => {
                    return Err(bad_follow_up(
                        "name an organization (`org`) or a new one (`newOrg`)",
                    ))
                }
            };
            if prefixes.is_empty() {
                return Err(bad_follow_up(
                    "an outbound approval at sign-in names its prefixes",
                ));
            }
            Ok(crate::types::SignInFollowUp::ApproveOutbound {
                org,
                new_org,
                package,
                prefixes,
                replace,
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AssertionBody {
    challenge_id: String,
    assertion: Assertion,
}

/// Verify an assertion for `challenge` and move the credential's counter.
/// `bound`: the ceremony may come from that package's frontend origin only;
/// `None` with `any_app`, from any package's (a sign-in there opens a session
/// bound to it). Answers the account and the package whose origin it came from.
async fn check_assertion(
    node: &Node,
    challenge: &[u8; 32],
    assertion: &Assertion,
    account: Option<&str>,
    step_up: bool,
    bound: Option<&str>,
    any_app: bool,
) -> Result<(String, Option<AppOrigin>), ApiError> {
    let base = if step_up { rp_step_up(node) } else { rp(node) };
    check_assertion_for(node, base, challenge, assertion, account, bound, any_app).await
}

async fn login_finish(
    State(node): State<Arc<Node>>,
    Json(body): Json<AssertionBody>,
) -> ApiResult<Json<SessionAnswer>> {
    // The account the passkey names, if this replica knows it: refused before
    // the challenge is spent when this node may not serve it, so the client
    // finishes the same ceremony on another node. (A replica that does not
    // know the passkey yet decides after the assertion is checked.)
    let named = node.sys(|s| {
        s.account_of_credential(&body.assertion.credential_id)
            .map(|(a, _)| a.account_id.clone())
    });
    if let Some(account) = named {
        if !serves(&node, &account).await {
            return Err(wrong_node());
        }
    }
    let Pending::Login {
        challenge,
        statement,
        session,
        then,
        ..
    } = take_pending(&node, &body.challenge_id).await?
    else {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not a login challenge",
        ));
    };
    let step_up = !then.is_empty();
    let (account, app) = check_assertion(
        &node,
        &challenge,
        &body.assertion,
        None,
        step_up,
        None,
        true,
    )
    .await?;
    // A session bound to an app's frontend never steps up for an organization; nor its sign-in.
    if step_up && app.is_some() {
        return Err(ApiError::forbidden(
            "a sign-in on an app's frontend approves nothing with it",
        ));
    }
    let consent = super::consent_value(&crate::proof::Consent {
        statement,
        assertion: body.assertion.clone(),
        // A sign-in: its activity entry comes from its session's opening.
        at: 0,
    })?;
    let Json(mut answer) = new_session(
        &node,
        &account,
        &body.assertion.credential_id,
        app,
        session,
        consent.clone(),
        then.clone(),
    )
    .await?;
    // The session stands whatever a follow-up answers: each answer says what applied.
    for (index, f) in then.into_iter().enumerate() {
        let crate::types::SignInFollowUp::ApproveOutbound { org, .. } = &f;
        let org = org.clone();
        answer.then.push(
            match super::approvals::approve_at_sign_in(&node, &account, f, &consent, index).await {
                Ok(Json(result)) => json!({ "index": index, "org": org, "result": result }),
                Err(e) => json!({ "index": index, "org": org, "error": e }),
            },
        );
    }
    Ok(Json(answer))
}

// ---------------------------------------------------------------- the account page

/// What the account page's session is bound to: the package that sent the person (and its
/// registered origin) and the app's holder key ([`crate::account_page`]).
pub(crate) struct PageBinding {
    pub(crate) from: AppOrigin,
    pub(crate) holder: String,
    /// The packages the session may open ([`opens_for`]).
    pub(crate) opens: BTreeSet<String>,
}

/// The account page's relying party: the cluster's rp-id on the node's own origins, never an app's.
fn account_page_rp(node: &Node) -> RelyingParty {
    RelyingParty {
        id: node.config.rp_id.clone(),
        origins: node.api_origins(),
        require_uv: false,
    }
}

/// The account page's sign-up options: the cluster's rp-id, no origin.
pub(crate) async fn account_page_register_begin(
    node: &Node,
    name: String,
    invite: Option<&str>,
) -> Result<Value, ApiError> {
    let begun = begin_registration(node, name, None, invite, None, None).await?;
    serde_json::to_value(begun).map_err(|e| ApiError::internal(&e.to_string()))
}

/// The account page's sign-up finish or its `412` retry, answered as
/// `/auth/passkey/register/finish` is, with a session bound to `page`.
pub(crate) async fn account_page_register_finish(
    node: &Node,
    body: Value,
    invite: Option<&str>,
    page: &PageBinding,
) -> Result<Value, ApiError> {
    let mut body: RegisterFinish = serde_json::from_value(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    // The request's invite and holder key, never the page's.
    body.invite = invite.map(str::to_owned);
    body.holder_key = None;
    let answer = finish_registration(node, None, body, Some(page)).await?;
    serde_json::to_value(answer).map_err(|e| ApiError::internal(&e.to_string()))
}

/// The account page's sign-in challenge: the cluster's rp-id, stating a session bound to
/// `holder` that may open `opens`, approving nothing else.
pub(crate) async fn account_page_login_begin(
    node: &Node,
    holder: String,
    opens: BTreeSet<String>,
) -> Result<Value, ApiError> {
    let begun = begin_login(node, None, Some(holder), opens, Vec::new(), None).await?;
    serde_json::to_value(begun).map_err(|e| ApiError::internal(&e.to_string()))
}

/// What an account page's sign-in assertion proved: the body, the statement and session it
/// signed, and the account.
type PageSignIn = (AssertionBody, crate::proof::Statement, NewSession, String);

/// An account page's sign-in assertion, verified on the page's own origins: an account
/// passkey (one held to a site answers there alone) over a login challenge for a session
/// bound to `holder`.
async fn verify_page_sign_in(
    node: &Node,
    body: Value,
    holder: Option<&str>,
) -> Result<PageSignIn, ApiError> {
    let body: AssertionBody = serde_json::from_value(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let named = node.sys(|s| {
        s.account_of_credential(&body.assertion.credential_id)
            .map(|(a, _)| a.account_id.clone())
    });
    if let Some(account) = named {
        if !serves(node, &account).await {
            return Err(wrong_node());
        }
    }
    let Pending::Login {
        challenge,
        statement,
        session,
        then,
        ..
    } = take_pending(node, &body.challenge_id).await?
    else {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not a login challenge",
        ));
    };
    if !then.is_empty() || session.holder.as_deref() != holder {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not this page's sign-in",
        ));
    }
    let (account, _on_the_node) = check_assertion_for(
        node,
        account_page_rp(node),
        &challenge,
        &body.assertion,
        None,
        None,
        false,
    )
    .await?;
    Ok((body, statement, session, account))
}

/// The account page's sign-in finish: an account passkey (one held to a site answers there
/// alone) over the challenge, then a session bound to `page`.
pub(crate) async fn account_page_login_finish(
    node: &Node,
    body: Value,
    page: &PageBinding,
) -> Result<Value, ApiError> {
    let (body, statement, session, account) =
        verify_page_sign_in(node, body, Some(page.holder.as_str())).await?;
    let consent = super::consent_value(&crate::proof::Consent {
        statement,
        assertion: body.assertion.clone(),
        // A sign-in: its activity entry comes from its session's opening.
        at: 0,
    })?;
    let Json(answer) = new_session(
        node,
        &account,
        &body.assertion.credential_id,
        Some(page.from.clone()),
        session,
        consent,
        Vec::new(),
    )
    .await?;
    serde_json::to_value(answer).map_err(|e| ApiError::internal(&e.to_string()))
}

/// The account screens' sign-in challenge ([`crate::account_page`]): the cluster's rp-id, on
/// the node's own origins, opening no session (the page holds a key of its own).
pub(crate) async fn account_page_manage_begin(node: &Node) -> Result<Value, ApiError> {
    let begun = begin_login(node, None, None, BTreeSet::new(), Vec::new(), None).await?;
    serde_json::to_value(begun).map_err(|e| ApiError::internal(&e.to_string()))
}

/// The account screens' sign-in finish: an account passkey over the challenge, on the node's
/// own origins (one held to a site answers there alone). Answers the account and the passkey
/// it signed in with; no session opens.
pub(crate) async fn account_page_manage_finish(
    node: &Node,
    body: Value,
) -> Result<(String, String), ApiError> {
    let (body, _statement, _session, account) = verify_page_sign_in(node, body, None).await?;
    Ok((account, body.assertion.credential_id))
}

/// The account page's add-passkey options for the account `p` it acts for.
pub(crate) async fn account_page_add_passkey_begin(
    node: &Node,
    p: &Principal,
) -> Result<Value, ApiError> {
    let begun = add_passkey_begin(node, p).await?;
    serde_json::to_value(begun).map_err(|e| ApiError::internal(&e.to_string()))
}

/// The account page's add-passkey finish, as `/auth/passkeys/add/finish` is, on the node's own origins.
pub(crate) async fn account_page_add_passkey_finish(
    node: &Node,
    p: &Principal,
    body: Value,
) -> Result<Value, ApiError> {
    let body: AddPasskeyFinish = serde_json::from_value(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let added = add_passkey_finish(node, p, account_page_rp(node), body).await?;
    serde_json::to_value(added).map_err(|e| ApiError::internal(&e.to_string()))
}

async fn passkey_add_begin(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<PasskeyChallenge>> {
    let p = holder(&node, &headers).await?;
    add_passkey_begin(&node, &p).await.map(Json)
}

/// A new passkey's creation options for `p`'s account, under the cluster's rp-id; the
/// account's own passkeys are excluded.
async fn add_passkey_begin(node: &Node, p: &Principal) -> Result<PasskeyChallenge, ApiError> {
    let account = p.account()?;
    let challenge = random::<32>();
    let id = put_pending(
        node,
        Pending::AddPasskey {
            challenge,
            account: account.clone(),
            expires: now_secs() + CHALLENGE_TTL,
        },
        None,
    )?;
    let (name, exclude): (String, Vec<Value>) = node.sys(|s| {
        s.accounts
            .records
            .get(&account)
            .map_or_else(Default::default, |a| {
                (
                    a.name.clone(),
                    a.passkeys
                        .iter()
                        .map(|c| json!({ "type": "public-key", "id": c.id }))
                        .collect(),
                )
            })
    });
    let shown = passkeys::passkey_user_name(
        &name,
        &node.config.cluster,
        &passkeys::cluster_tag(node),
        None,
    );
    Ok(PasskeyChallenge {
        challenge_id: id,
        options: json!({
            "challenge": b64url(&challenge),
            "rp": { "id": node.config.rp_id, "name": "Calimero" },
            "user": { "id": b64url(&random::<16>()), "name": shown, "displayName": shown },
            "pubKeyCredParams": [ { "type": "public-key", "alg": -7 }, { "type": "public-key", "alg": -8 } ],
            "excludeCredentials": exclude,
            "attestation": "none",
        }),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AddPasskeyFinish {
    challenge_id: String,
    registration: Registration,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// What a person approves when adding a passkey (`__add_passkey`).
fn add_passkey_args(cred: &calimero_identity::Credential) -> Value {
    json!({ "credentialId": cred.id, "publicKey": cred.public_key })
}

/// Add a passkey: the registration is checked first, then a passkey the
/// account already has approves exactly that credential (412 first). The
/// retry carries the approval; the registration it repeats was spent by the
/// first request, and the credential comes back with the challenge.
async fn passkey_add_finish(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<AddPasskeyFinish>,
) -> ApiResult<Json<PasskeyAdded>> {
    let p = holder(&node, &headers).await?;
    add_passkey_finish(&node, &p, rp(&node), body)
        .await
        .map(Json)
}

/// [`passkey_add_finish`] for `p`, the registration made on one of `relying`'s origins.
async fn add_passkey_finish(
    node: &Node,
    p: &Principal,
    relying: RelyingParty,
    body: AddPasskeyFinish,
) -> Result<PasskeyAdded, ApiError> {
    let account = p.account()?;
    let made = if body.confirm.is_some() {
        None
    } else {
        let Pending::AddPasskey {
            challenge,
            account: issued,
            ..
        } = take_pending(node, &body.challenge_id).await?
        else {
            return Err(ApiError::bad_request(
                "WRONG_CHALLENGE",
                "not an add-passkey challenge",
            ));
        };
        if issued != account {
            return Err(ApiError::forbidden("challenge issued to another account"));
        }
        Some(
            verify_registration(&relying, &challenge, &body.registration)
                .map_err(|e| ApiError::bad_request("BAD_REGISTRATION", &e.to_string()))?,
        )
    };
    let args = made.as_ref().map_or(Value::Null, add_passkey_args);
    let carry = made.and_then(|c| serde_json::to_value(c).ok());
    let c = consent_minted(
        node,
        p,
        &format!("account:{account}"),
        "__add_passkey",
        &args,
        carry,
        body.confirm,
    )
    .await?;
    let cred: calimero_identity::Credential = c
        .carry
        .and_then(|v| serde_json::from_value(v).ok())
        .filter(|cred| add_passkey_args(cred) == c.args)
        .ok_or_else(|| ApiError::bad_request("WRONG_CHALLENGE", "not an add-passkey approval"))?;
    let id = cred.id.clone();
    let _ok = node
        .sys_write(&SystemCmd::AddPasskey {
            account,
            credential: cred,
            consent: c.consent,
            at: command_time(node),
        })
        .await?;
    Ok(PasskeyAdded { credential_id: id })
}

/// Remove a passkey: the account's, approved with a passkey (412 first; the retry's JSON body
/// carries `confirm`); it may wait, and the answer names it ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
async fn passkey_remove(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(cred): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult<Json<ChangeStarted>> {
    let p = holder(&node, &headers).await?;
    remove_passkey(&node, &p, cred, body.and_then(|Json(b)| b.confirm))
        .await
        .map(|v| Json(ChangeStarted::from_answer(&v)))
}

/// [`passkey_remove`] for `p`: a session's holder, or the consent page's principal on the
/// node's account page ([`crate::account_page`]).
pub(crate) async fn remove_passkey(
    node: &Node,
    p: &Principal,
    cred: String,
    confirm: Option<ConfirmBody>,
) -> Result<Value, ApiError> {
    let account = p.account()?;
    let consent = consent(
        node,
        p,
        &format!("account:{account}"),
        "__remove_passkey",
        &json!({ "credentialId": cred }),
        confirm,
    )
    .await?;
    let now = command_time(node);
    let out = node
        .sys_write(&SystemCmd::RemovePasskey {
            account: account.clone(),
            credential_id: cred.clone(),
            now,
            consent,
        })
        .await?;
    let started = ChangeStarted::from_answer(&out);
    if started.pending.is_some() {
        return Ok(json!(started));
    }
    // With sessions sharded, the sessions the passkey opened are in the session
    // groups: they end there too.
    let _revoked = node
        .revoke_sessions_everywhere(&account, now, Some(&cred))
        .await?;
    Ok(json!(started))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RefreshBody {
    refresh_token: String,
    /// The holder's signature, required for a token bound to a holder key
    /// ([`RefreshRecord::holder`]) and ignored for any other.
    #[serde(default)]
    holder_proof: Option<crate::types::HolderProof>,
    /// The packages the session goes on opening, for one that gives some up: of those it may
    /// open, the ones named here ([`RefreshRecord::opens`]). Absent: all of them.
    #[serde(default)]
    opens: Option<BTreeSet<String>>,
}

/// A token bound to a holder key is used only with that key's proof: `401 HOLDER_PROOF_REQUIRED`
/// without one, `401 BAD_HOLDER_PROOF` for one that does not verify. Judged before anything is
/// written, so a copy of the token taken off the device neither refreshes nor spends it.
fn check_holder(
    rec: &RefreshRecord,
    hash: &str,
    proof: Option<&crate::types::HolderProof>,
) -> Result<(), ApiError> {
    let Some(holder) = &rec.holder else {
        return Ok(());
    };
    let Some(proof) = proof else {
        return Err(ApiError::new(
            401,
            "HOLDER_PROOF_REQUIRED",
            "this refresh token is bound to a device key: send its holderProof",
        ));
    };
    crate::proof::verify_refresh_holder(holder, hash, proof.at, &proof.signature, now_secs())
        .map_err(|why| ApiError::new(401, "BAD_HOLDER_PROOF", why))
}

/// A session this node cannot judge yet.
pub(super) fn behind() -> ApiError {
    ApiError::unavailable("this node is behind the cluster; try again")
}

async fn refresh(
    State(node): State<Arc<Node>>,
    Json(body): Json<RefreshBody>,
) -> ApiResult<Json<SessionAnswer>> {
    let limit = crate::node::REFRESH_TIMEOUT;
    #[cfg(feature = "testing")]
    let limit = crate::testing::refresh_limit(&node.config.public_url).unwrap_or(limit);
    let by = tokio::time::Instant::now() + limit;
    let old_hash = b64url(&sha256(body.refresh_token.as_bytes()));
    let token = body.refresh_token.as_str();
    let caught_up_by = || async {
        let fresh = tokio::time::timeout_at(by, node.refresh_fresh(token)).await;
        fresh.unwrap_or(false)
    };
    // Its session group is not open here: this node just started.
    let closed = || {
        crate::system::shard::refresh_shard(token).is_some_and(|k| node.hosted_session(k).is_none())
    };
    // From its group alone, where the token names one: root may hold an older copy.
    let live = || {
        if closed() {
            return None;
        }
        node.refresh_sys(token, |s| s.sessions.refresh.get(&old_hash))
    };
    let mut found = live();
    let mut caught_up = true;
    if found.is_none() {
        // Not here yet, or exchanged or revoked already: this replica may be
        // behind, so bring it up to what the cluster has committed (a read
        // index) before telling a token issued elsewhere from a reused one
        // (revoke the session) or an unknown one. The round returns as soon as
        // this replica has caught up, so a revoked token is refused at once
        // rather than after waiting `read_wait` for a record that will not come.
        caught_up = caught_up_by().await;
        if closed() {
            return Err(behind());
        }
        found = live();
    }
    let mut root_fresh = true;
    if found.is_none() && crate::system::shard::refresh_shard(token).is_some() {
        (found, root_fresh) =
            rehome_root_session(&node, &old_hash, body.holder_proof.as_ref(), caught_up, by)
                .await?;
    }
    let Some(rec) = found else {
        // A token already exchanged, presented again: someone else holds a
        // copy, so the session it belongs to ends here. `RefreshReused` is
        // refused at apply for a token never exchanged, so a replica that
        // could not catch up lets the system log decide rather than answer
        // "unknown" to a thief from a stale view.
        let rotated = node.refresh_sys(token, |s| s.sessions.rotated(&old_hash));
        // A token bound to a holder key ends its session only with that key's proof: a copy
        // of an old token taken off the device cannot sign its owner out. Judged here before
        // anything is written, and again at apply (`sessions::authorize_reuse`), which also
        // decides for a replica that could not catch up.
        if let Some(rotated) = rotated {
            return Err(
                end_reused(&node, rotated, &old_hash, body.holder_proof.as_ref(), by).await,
            );
        }
        if !caught_up {
            let revoked = node
                .sys_write_by(
                    &SystemCmd::RefreshReused {
                        hash: old_hash,
                        now: now_secs(),
                        holder_proof: body.holder_proof.clone(),
                        session: None,
                        // This replica may not know the token's session; the token names its
                        // shard, so the reuse still reaches the group that exchanged it.
                        shard: crate::system::shard::refresh_shard(token),
                    },
                    by,
                )
                .await;
            if revoked.is_ok() {
                return Err(ApiError::unauthenticated(
                    "refresh token already used; the session is revoked",
                ));
            }
            // Not exchanged at the leader either: it may be a token issued
            // after this replica fell behind, so do not call it unknown.
            return Err(behind());
        }
        // Root may hold a session this replica of it does not know yet.
        if !root_fresh {
            return Err(behind());
        }
        return Err(ApiError::unauthenticated("unknown refresh token"));
    };
    // Decided before the token is spent: a `421 WRONG_NODE` leaves it valid
    // for another node, where presenting it again would otherwise look like a
    // stolen copy and revoke the session.
    if !serves(&node, &rec.account).await {
        return Err(wrong_node());
    }
    check_holder(&rec, &old_hash, body.holder_proof.as_ref())?;
    // The one time this refresh is judged at, here and in the log: a token does not expire on
    // the way there.
    let now = now_secs();
    if rec.expires_at <= now {
        // It may have been exchanged where this replica does not see it yet.
        if !caught_up_by().await {
            return Err(behind());
        }
        // Gone here, it may only have been forgotten: the group says whether it was exchanged.
        if let Some(used) = node.refresh_sys(token, |s| s.sessions.rotated(&old_hash)) {
            return Err(end_reused(&node, used, &old_hash, body.holder_proof.as_ref(), by).await);
        }
        return Err(ApiError::unauthenticated("refresh token expired"));
    }
    // The read-index rounds this refresh needs, each made once and the two
    // together: root's for its origin, its passkey (root's) and a kept token's
    // checks; the session group's for a kept token's record.
    let opens = match body.opens {
        Some(kept) => rec.opens.intersection(&kept).cloned().collect(),
        None => rec.opens.clone(),
    };
    // Giving some up is a change the log makes.
    let keepable = opens == rec.opens && keepable(&node, &rec, now);
    let root_round = rec.origin.is_some() || rec.passkey.is_some() || keepable;
    let group_round = keepable;
    let rounds =
        futures_util::future::join(async { !root_round || node.sys_fresh().await }, async {
            !group_round || node.session_fresh(&rec.session).await
        });
    let (root_fresh, group_fresh) = tokio::time::timeout_at(by, rounds)
        .await
        .unwrap_or((false, false));
    // A session opened with a passkey the account no longer has is over: its
    // records are its session group's, the passkeys root's, so judged here on
    // root's directory, fresh.
    let passkey_gone = rec.passkey.as_ref().is_some_and(|passkey| {
        node.sys(|s| s.accounts.credentials.get(passkey).as_ref() != Some(&rec.account))
    });
    // Judged on the cluster's latest state: a removal made through another
    // node holds here at once.
    let origin_removed = rec
        .origin
        .as_ref()
        .is_some_and(|o| !origin_holds(&node, rec.app.as_deref(), o, &rec.registration));
    if passkey_gone || origin_removed {
        // Added a moment ago, it may be what this replica of root has not applied yet.
        return Err(if !root_fresh {
            behind()
        } else if passkey_gone {
            ApiError::unauthenticated("the passkey this session used was removed")
        } else {
            origin_gone()
        });
    }
    if keepable && root_fresh && group_fresh {
        if let Some(kept) = kept_refresh(&node, &body.refresh_token, &old_hash, &rec)? {
            return Ok(kept);
        }
    }
    #[cfg(feature = "testing")]
    crate::testing::pass_refresh(&node.config.public_url).await;
    let new_refresh = super::refresh_token_for(&rec.session);
    let record = RefreshRecord {
        account: rec.account.clone(),
        session: rec.session.clone(),
        expires_at: now + rec.ttl(),
        passkey: rec.passkey.clone(),
        app: rec.app.clone(),
        origin: rec.origin.clone(),
        registration: rec.registration.clone(),
        key: crate::proof::refresh_key(&new_refresh),
        opened_at: rec.opened_at,
        holder: rec.holder.clone(),
        opens,
    };
    let new_hash = b64url(&sha256(new_refresh.as_bytes()));
    // Signed with the presented token's key: the log exchanges a token only
    // for whoever holds it, never for a node that only saw its hash.
    let signature = crate::proof::sign_refresh_use(
        &body.refresh_token,
        &crate::proof::refresh_use_message(
            &old_hash,
            &new_hash,
            &record.key,
            &record.session,
            record.expires_at,
            now,
        ),
    );
    let exchange = SystemCmd::UseRefresh {
        old_hash: old_hash.clone(),
        new_hash: new_hash.clone(),
        record,
        now,
        signature,
    };
    // Only this request made the new token: a log that holds it took this exchange, and only
    // the answer was lost, so nobody used the old token twice.
    let taken = |answer: Result<Value, ApiError>| match answer {
        Err(e) if e.code == crate::system::codes::REFRESH_EXCHANGED => Ok(()),
        answer => answer.map(drop),
    };
    let send = || async {
        #[cfg(feature = "testing")]
        crate::testing::note_exchange(&node.config.public_url);
        taken(node.sys_write_by(&exchange, by).await)
    };
    let mut exchanged = send().await;
    let (mut fresh, mut still_live) = (false, true);
    for last_look in [false, true] {
        let Err(e) = &exchanged else { break };
        let undecided = e.status >= 500;
        fresh = caught_up_by().await;
        let made;
        (made, still_live) = node.refresh_sys(token, |s| {
            let tokens = &s.sessions.refresh;
            (
                tokens.contains_key(&new_hash),
                tokens.contains_key(&old_hash),
            )
        });
        if made {
            exchanged = Ok(());
        }
        if made || fresh || !undecided || last_look || !crate::node::time_to_write(by) {
            break;
        }
        // Neither the log nor this replica could tell: the log is asked once more.
        exchanged = send().await;
    }
    if let Err(e) = exchanged {
        // The group held the token live and no longer does: it was used, or its session ended. Not
        // forgotten: that takes a day past its expiry (`EXPIRED_TOKEN_KEEP_SECS`).
        if fresh && !still_live {
            return Err(end_reused(&node, rec, &old_hash, body.holder_proof.as_ref(), by).await);
        }
        // Not decided: the token may still be live, so the client tries again.
        if e.status >= 500 {
            return Err(e);
        }
        if fresh {
            return Err(ApiError::unauthenticated(&e.message));
        }
        // This replica still saw the token as live, but the log had exchanged
        // it already: a copy, decided by the log itself (`RefreshReused` is
        // refused at apply for a token never exchanged).
        node.note_session_moved(&rec.session, by).await?;
        let revoked = node
            .sys_write_by(
                &SystemCmd::RefreshReused {
                    hash: old_hash,
                    now: now_secs(),
                    // Checked against this token's live record above (`check_holder`); the log
                    // judges it again against the exchanged one.
                    holder_proof: body.holder_proof.clone(),
                    session: Some(rec.session.clone()),
                    shard: None,
                },
                by,
            )
            .await;
        return Err(match revoked {
            Ok(_) => {
                ApiError::unauthenticated("refresh token already used; the session is revoked")
            }
            Err(undecided) if undecided.status >= 500 => undecided,
            Err(_) => ApiError::unauthenticated(&e.message),
        });
    }
    let expires_at = now_secs() + SESSION_TTL;
    let token = session_token(
        &node,
        SessionClaims {
            account: rec.account.clone(),
            session: rec.session,
            expires_at,
            passkey: rec.passkey,
            app: rec.app,
            origin: rec.origin,
            registration: rec.registration,
            node: 0,
            key: String::new(),
        },
    )?;
    Ok(Json(SessionAnswer {
        account_id: rec.account,
        session_token: token,
        expires_at,
        refresh_token: new_refresh,
        then: Vec::new(),
    }))
}

/// The refusal of an app a session may not open without the passkey: the app signs in itself.
fn not_opened(why: &str) -> ApiError {
    ApiError::new(403, "APP_NOT_APPROVED", why)
}

/// The live session of refresh token `token`, whose holder `holder_proof` proves, on fresh
/// state: who [`open_app_session`] opens an app for. Spends nothing.
pub(crate) async fn opener_session(
    node: &Node,
    token: &str,
    holder_proof: Option<&crate::types::HolderProof>,
) -> Result<RefreshRecord, ApiError> {
    let from = b64url(&sha256(token.as_bytes()));
    // Fresh first: a sign-out or an exchange made through another node a moment ago holds here.
    let (group, root) =
        futures_util::future::join(node.refresh_fresh(token), node.sys_fresh()).await;
    if !group || !root {
        return Err(ApiError::unavailable(
            "this node is behind the cluster; open the app again",
        ));
    }
    // An exchanged token is refused as an unknown one: a refresh, not this, judges its reuse.
    let rec = node
        .refresh_sys(token, |s| {
            s.sessions
                .refresh
                .get(&from)
                .filter(|r| r.expires_at > now_secs() && !s.sessions.is_revoked(&r.session))
        })
        .ok_or_else(|| {
            ApiError::unauthenticated("unknown refresh token; refresh the session first")
        })?;
    if !serves(node, &rec.account).await {
        return Err(wrong_node());
    }
    check_holder(&rec, &from, holder_proof)?;
    Ok(rec)
}

/// Open the app `page` binds to for the holder of refresh token `token`, in the token's session
/// `rec` ([`opener_session`]):
/// a session of the app's own, bound to its holder key. The passkey that opened the token's
/// session approved it ([`RefreshRecord::opens`]), which the log judges again; here, on fresh
/// system state, that the passkey is still the account's and answers on the app's site, and that
/// one publisher signs both packages, so no app opens another's. The token is not spent.
/// Spec: [Sessions that open other apps](https://calimero-network.github.io/core/protocol/identities/#sessions-that-open-other-apps)
pub(crate) async fn open_app_session(
    node: &Node,
    token: &str,
    rec: &RefreshRecord,
    page: &PageBinding,
) -> Result<Value, ApiError> {
    let from = b64url(&sha256(token.as_bytes()));
    let target = &page.from;
    let (Some(opener), true) = (&rec.app, rec.opens.contains(&target.package)) else {
        return Err(not_opened(
            "this session's passkey did not approve opening this app; sign in to it",
        ));
    };
    if rec
        .origin
        .as_ref()
        .is_some_and(|origin| !origin_holds(node, Some(opener.as_str()), origin, &rec.registration))
    {
        return Err(origin_gone());
    }
    let passkey = rec.passkey.clone().ok_or_else(|| {
        not_opened("this session was opened without a passkey; sign in to the app")
    })?;
    let (one_publisher, held, site) = node.sys(|s| {
        let signer = |p: &str| s.packages.records.get(p).map(|r| r.signer_id.clone());
        (
            signer(opener).is_some_and(|a| signer(&target.package) == Some(a)),
            s.accounts.credentials.get(&passkey).as_ref() == Some(&rec.account),
            s.accounts
                .records
                .get(&rec.account)
                .and_then(|a| a.passkey_sites.get(&passkey).cloned()),
        )
    });
    if !held {
        return Err(ApiError::unauthenticated(
            "the passkey this session used was removed",
        ));
    }
    if !one_publisher {
        return Err(not_opened(
            "a session opens only apps of its own app's publisher",
        ));
    }
    if !super::site_admits(site.as_deref(), Some(target)) {
        return Err(not_opened(
            "this session's passkey was made for another site; sign in to the app",
        ));
    }
    let new = NewSession::within(rec.session.clone(), Some(page.holder.clone()));
    let origin = target.registered();
    let record = RefreshRecord {
        opened_at: rec.opened_at,
        ..new.record(
            &rec.account,
            &passkey,
            Some(target.package.clone()),
            origin.clone(),
            target.registration.clone(),
        )
    };
    let session = session_token_for(
        node,
        &rec.account,
        &passkey,
        record.app.clone(),
        origin,
        target.registration.clone(),
        &new,
    )?;
    let (hash, now) = (new.hash(), now_secs());
    let signature = crate::proof::sign_refresh_use(
        token,
        &crate::proof::open_app_message(&from, &hash, &record, now),
    );
    let _ok = node
        .sys_write(&SystemCmd::OpenAppSession {
            from,
            hash,
            record,
            now,
            signature,
        })
        .await?;
    info!(%opener, package = %target.package, "a session opened another app");
    let Json(answer) = session_answer(&rec.account, &session, &new);
    serde_json::to_value(answer).map_err(|e| ApiError::internal(&e.to_string()))
}

/// Ends the session of exchanged token `old`, presented again, and answers the refusal. By the
/// session's name: its group keeps only so many exchanged tokens, and may forget this one first.
async fn end_reused(
    node: &Node,
    old: RefreshRecord,
    hash: &str,
    holder_proof: Option<&crate::types::HolderProof>,
    by: tokio::time::Instant,
) -> ApiError {
    let ended = async {
        check_holder(&old, hash, holder_proof)?;
        node.note_session_moved(&old.session, by).await?;
        let end = SystemCmd::RevokeSession {
            session: old.session,
            actor: old.account,
            now: now_secs(),
        };
        node.sys_write_by(&end, by).await
    };
    match ended.await {
        Ok(_) => ApiError::unauthenticated("refresh token already used; the session is revoked"),
        Err(e) => e,
    }
}

/// Moves a session only root holds, after a founding from backups, into its group; `None` when
/// there is none to move (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
/// With it, whether this node's replica of root had caught up.
async fn rehome_root_session(
    node: &Node,
    hash: &str,
    holder_proof: Option<&crate::types::HolderProof>,
    group_fresh: bool,
    by: tokio::time::Instant,
) -> Result<(Option<RefreshRecord>, bool), ApiError> {
    let round = node.sys_fresh_with(std::time::Duration::ZERO);
    let root_fresh = tokio::time::timeout_at(by, round)
        .await
        .is_ok_and(|(_index, fresh)| fresh);
    let (live, rotated) = node.sys(|s| {
        // With the token of every app the session opened.
        let live = s.sessions.refresh.get(hash);
        let live = live.map(|rec| (s.sessions.live_of(&rec.session), rec));
        (live, s.sessions.rotated(hash))
    });
    // Its end may be what this replica has not applied yet.
    if (live.is_some() || rotated.is_some()) && !(root_fresh && group_fresh) {
        return Err(behind());
    }
    if let Some(old) = rotated {
        return Err(end_reused(node, old, hash, holder_proof, by).await);
    }
    let Some((tokens, rec)) = live else {
        return Ok((None, root_fresh));
    };
    if node.sys(|s| s.sessions.is_revoked(&rec.session)) {
        return Err(ApiError::unauthenticated("session revoked"));
    }
    let in_group = || {
        node.session_sys(&rec.session, |s| {
            (s.sessions.refresh.get(hash), s.sessions.holds(&rec.session))
        })
    };
    let (here, held) = in_group();
    if held {
        return Ok((here, root_fresh));
    }
    let session = rec.session.clone();
    let out = node
        .sys_write_by(&SystemCmd::MoveSession { session, tokens }, by)
        .await?;
    if out["moved"] == json!(true) {
        return Ok((Some(rec), root_fresh));
    }
    // Another refresh moved it, or it ended: what the group says, once this replica has it.
    let caught_up = tokio::time::timeout_at(by, node.session_fresh(&rec.session)).await;
    if !caught_up.unwrap_or(false) {
        return Err(behind());
    }
    Ok((in_group().0, root_fresh))
}

/// Whether `rec`'s token is young enough to be kept rather than exchanged
/// ([`kept_refresh`]): it uses a key and is younger than
/// `Config::refresh_rotate_after`.
fn keepable(node: &Node, rec: &RefreshRecord, now: u64) -> bool {
    !rec.key.is_empty()
        && now.saturating_sub(rec.issued_at()) < node.config.refresh_rotate_after.as_secs()
}

/// A refresh that keeps its token and writes nothing to the system log: the
/// token is younger than `Config::refresh_rotate_after`, and the cluster's
/// latest system state (a read index the system leader confirmed) still holds
/// it, live, for a session that is not revoked, of an account that still has
/// the passkey it was opened with. So a sign-out, a sign-out everywhere, a
/// recovery or a passkey removal committed through any node before this
/// refresh ends it here, and no node mints a session for a token the log does
/// not hold. `None`: the log decides, by exchanging the token (`UseRefresh`):
/// it is old enough to rotate, it uses no key (`RefreshRecord::key`), this
/// replica could not catch up, or the fresh state no longer holds it (revoked,
/// or exchanged elsewhere, which the log then tells from a stolen copy).
/// Called once the caller made root's and the session group's read-index
/// rounds ([`keepable`] says when it may be).
fn kept_refresh(
    node: &Node,
    token: &str,
    hash: &str,
    rec: &RefreshRecord,
) -> Result<Option<Json<SessionAnswer>>, ApiError> {
    let now = now_secs();
    if !keepable(node, rec, now) {
        return Ok(None);
    }
    // The session's records are its group's; its passkey is root's.
    let passkey_held = node.sys(|s| {
        rec.passkey
            .as_ref()
            .is_none_or(|p| s.accounts.credentials.get(p).as_ref() == Some(&rec.account))
    });
    let live = passkey_held
        && node.session_sys(&rec.session, |s| {
            s.sessions.refresh.get(hash).as_ref() == Some(rec)
                && rec.expires_at > now
                && !s.sessions.is_revoked(&rec.session)
        });
    if !live {
        return Ok(None);
    }
    let expires_at = now_secs() + SESSION_TTL;
    let session = session_token(
        node,
        SessionClaims {
            account: rec.account.clone(),
            session: rec.session.clone(),
            expires_at,
            passkey: rec.passkey.clone(),
            app: rec.app.clone(),
            origin: rec.origin.clone(),
            registration: rec.registration.clone(),
            node: 0,
            key: String::new(),
        },
    )?;
    Ok(Some(Json(SessionAnswer {
        account_id: rec.account.clone(),
        session_token: session,
        expires_at,
        refresh_token: token.to_owned(),
        then: Vec::new(),
    })))
}

async fn logout(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult {
    let p = person(&node, &headers).await?;
    let session = p.session.map(|s| s.session).unwrap_or_default();
    let actor = p.caller.account().unwrap_or_default().to_owned();
    end_session(&node, session, actor, now_secs()).await
}

/// Ends `actor`'s session, and has its group remember it ([`Node::note_session_moved`]), both
/// within one write's time.
async fn end_session(node: &Node, session: String, actor: String, now: u64) -> ApiResult {
    let by = crate::node::system_write_deadline();
    node.note_session_moved(&session, by).await?;
    let end = SystemCmd::RevokeSession {
        session,
        actor,
        now,
    };
    let _ok = node.sys_write_by(&end, by).await?;
    Ok(Json(json!({})))
}

/// Sign out everywhere: revoke every session of the caller's account.
async fn logout_all(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    let now = now_secs();
    let mut out = node
        .sys_write(&SystemCmd::RevokeAllSessions {
            actor: actor.clone(),
            now,
        })
        .await?;
    // With sessions sharded, the account's sessions live in the session groups.
    let elsewhere = node.revoke_sessions_everywhere(&actor, now, None).await?;
    if elsewhere > 0 {
        out["revoked"] = json!(out["revoked"].as_u64().unwrap_or(0) + elsewhere);
    }
    Ok(Json(out))
}

/// The most sessions `GET /auth/sessions` lists: the newest opened ([`session_key`]).
const MAX_SESSIONS_LISTED: usize = 256;

/// The longest session id `DELETE /auth/sessions/{session}` looks up (ids
/// are 22 characters, `NewSession`); a longer one is no session.
const MAX_SESSION_ID_CHARS: usize = 64;

/// The account's live sessions, newest opened first: each one's passkey, the
/// package and registered origin it is bound to, when it opened (`null`:
/// before the node kept it) and when its refresh token was last exchanged.
/// A refresh token younger than `Config::refresh_rotate_after` (an hour) is
/// kept without a write, and a session token lives [`SESSION_TTL`], so a
/// session may have been used up to that much after `lastActiveAt`.
fn account_sessions(
    s: &SystemState,
    account: &str,
    current: Option<&str>,
    now: u64,
) -> Vec<SessionView> {
    let mut latest: BTreeMap<String, RefreshRecord> = BTreeMap::new();
    for (_, r) in s.sessions.refresh.find(
        "account",
        &crate::system::rows::owned(crate::system::shard::Family::Accounts, account),
        None,
        None,
    ) {
        if r.expires_at <= now || s.sessions.is_revoked(&r.session) {
            continue;
        }
        match latest.get_mut(&r.session) {
            Some(seen) => {
                // The session's own app stands for it, not one it opened.
                if (!r.opens.is_empty(), r.expires_at) > (!seen.opens.is_empty(), seen.expires_at) {
                    *seen = r;
                }
            }
            None => {
                let _prev = latest.insert(r.session.clone(), r);
            }
        }
    }
    let mut sessions: Vec<SessionView> = latest
        .into_values()
        .map(|r| SessionView {
            session: r.session.clone(),
            passkey: r.passkey.clone(),
            app: r.app.clone(),
            origin: r.origin.clone(),
            opened_at: (r.opened_at > 0).then_some(r.opened_at),
            last_active_at: r.issued_at(),
            current: current == Some(r.session.as_str()),
        })
        .collect();
    sessions.sort_by_key(session_key);
    sessions.truncate(MAX_SESSIONS_LISTED);
    sessions
}

/// `GET /auth/sessions`: the caller's own sessions ([`account_sessions`]).
/// The account holder's alone, on the cluster's own origin: never an API key
/// or a package-bound session, which would learn the other apps and origins
/// the person signs in to.
async fn sessions_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<SessionList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let current = p.session.as_ref().map(|c| c.session.clone());
    let now = now_secs();
    let _caught_up = node.sessions_fresh().await;
    // With sessions sharded, an account's sessions spread over every session
    // group: listed from each, root's (unsharded) ones too.
    let mut sessions = node.sys(|s| account_sessions(s, &account, current.as_deref(), now));
    // Root's copy of a session that moved into its group says nothing of it any more.
    sessions.retain(|v| !node.session_moved(&v.session));
    for g in node.hosted_sessions() {
        sessions.extend(
            g.read_local(|m, _| account_sessions(&m.state, &account, current.as_deref(), now)),
        );
    }
    sessions.sort_by_key(session_key);
    // A session root opened is in its group too (`PutSession`): listed once.
    let mut seen = std::collections::BTreeSet::new();
    sessions.retain(|v| seen.insert(v.session.clone()));
    sessions.truncate(MAX_SESSIONS_LISTED);
    let (items, next) = report::page_of(sessions, after.as_deref(), limit, session_key);
    Ok(Json(SessionList { items, next }))
}

/// A session's place in the list: newest opened first, then by id. Neither changes as the
/// session refreshes, so a page boundary holds.
fn session_key(v: &SessionView) -> String {
    format!("{:020}:{}", u64::MAX - v.opened_at.unwrap_or(0), v.session)
}

/// `DELETE /auth/sessions/{session}`: end one of the caller's own sessions,
/// gated as sign-out everywhere is (the account holder's session, no
/// passkey asked: it ends less than that does). A session the account does
/// not hold live, another account's included, is `404`, so the answer tells
/// nothing about anyone else's; `RevokeSession` judges it again at apply.
async fn session_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(session): Path<String>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    if session.len() > MAX_SESSION_ID_CHARS {
        return Err(ApiError::not_found("no such session"));
    }
    // A session opened through another node a moment ago is the caller's too.
    let group_fresh = node.session_fresh(&session).await;
    let now = now_secs();
    // Its note alone counts too: an end the log did not take left it, and is asked for again.
    let live = |s: &SystemState| {
        let mut held = s.sessions.tokens_of(&session);
        held.extend(s.sessions.exchanged_of(&session));
        !s.sessions.is_revoked(&session)
            && (held.iter()).any(|r| r.account == account && r.expires_at > now)
    };
    // Root's until its first refresh moves it, on a cluster founded again from its backups.
    let held =
        || node.session_sys(&session, live) || (!node.session_moved(&session) && node.sys(live));
    if !held() {
        let fresh = group_fresh && node.sys_fresh().await;
        if !held() {
            return Err(if fresh {
                ApiError::not_found("no such session")
            } else {
                behind()
            });
        }
    }
    end_session(&node, session, account, now).await
}

/// `GET /auth/activity`: what the caller's passkeys did, newest first
/// (`Accounts::activity`): each sign-in, with the package and origin
/// its session is bound to, and each change a passkey approved, with the
/// method and subject its consent states. The account holder's alone, as
/// `GET /auth/sessions` is: never an API key or a package-bound session,
/// which would learn the other apps the person signs in to and what they
/// approve; no one else (operator, organization admin, deployment manager)
/// has a route to it.
async fn activity_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<ActivityList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let (items, next) = node.sys(|s| {
        let log = s.accounts.activity.get(&account).unwrap_or_default();
        activity_page(&log, after.as_deref(), limit)
    });
    Ok(Json(ActivityList { items, next }))
}

/// One page of an activity `log`, newest first.
fn activity_page(
    log: &std::collections::VecDeque<crate::types::ActivityEntry>,
    after: Option<&str>,
    limit: usize,
) -> (Vec<ActivityView>, Option<String>) {
    let (page, next) = report::newest_first_page(log.iter(), |e| e.at, after, limit);
    (page.into_iter().map(activity_entry).collect(), next)
}

/// One activity entry as `GET /auth/activity` lists it: every key present,
/// the ones its kind does not have `null`.
fn activity_entry(e: &crate::types::ActivityEntry) -> ActivityView {
    use crate::types::Activity;
    let view = |kind: &str| ActivityView {
        at: e.at,
        passkey: e.passkey.clone(),
        kind: kind.to_owned(),
        ..ActivityView::default()
    };
    match &e.what {
        Activity::SignIn { app, origin } => ActivityView {
            app: app.clone(),
            origin: origin.clone(),
            ..view("signIn")
        },
        Activity::Approval { method, subject } => ActivityView {
            method: Some(method.clone()),
            subject: Some(subject.clone()),
            ..view("approval")
        },
        Activity::PasskeyAdded { credential_id } => ActivityView {
            credential_id: Some(credential_id.clone()),
            ..view("passkeyAdded")
        },
        Activity::ChangeStarted { change, ready_at } => ActivityView {
            change: Some(change.clone()),
            ready_at: Some(*ready_at),
            ..view("changeStarted")
        },
        Activity::ChangeCancelled { change } => ActivityView {
            change: Some(change.clone()),
            ..view("changeCancelled")
        },
        Activity::ChangeApplied { change } => ActivityView {
            change: Some(change.clone()),
            ..view("changeApplied")
        },
        Activity::RecoveryStarted { ready_at } => ActivityView {
            ready_at: Some(*ready_at),
            ..view("recoveryStarted")
        },
    }
}

async fn me(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult<Json<AccountView>> {
    let p = signed_in(&node, &headers).await?;
    let account = p.account()?;
    // An instance's own site learns the account's name and that instance's organization alone;
    // a key held to some methods the name.
    let methods_only = p.methods_only();
    let (acc, orgs, (recovery, pending), whole, changes) = node.sys(|s| {
        let acc = s.accounts.records.get(&account);
        let site = p
            .site_instance(s)
            .map(|app| s.apps.records.get(&app).map(|a| a.org.clone()));
        let whole = site.is_none() && !methods_only;
        let changes = s
            .accounts
            .changes
            .get(&account)
            .filter(|_| whole)
            .cloned()
            .unwrap_or_default();
        let recovery = (
            whole && s.recovery.codes.values().any(|a| *a == account),
            s.recovery
                .pending
                .get(&account)
                .filter(|_| whole)
                .map(|p| p.view(&account)),
        );
        let orgs: Vec<AccountOrg> = s
            .orgs
            .records
            .values()
            .filter(|_| !methods_only)
            .filter(|o| {
                site.as_ref()
                    .is_none_or(|org| org.as_ref() == Some(&o.org_id))
            })
            .filter(|o| p.within_org(&o.org_id).is_ok())
            .filter_map(|o| {
                o.role(&account).map(|role| AccountOrg {
                    org_id: o.org_id.clone(),
                    name: o.name.clone(),
                    role,
                    personal: o.personal,
                })
            })
            .collect();
        (acc, orgs, recovery, whole, changes)
    });
    let acc = acc.ok_or_else(|| ApiError::not_found("account"))?;
    Ok(Json(AccountView {
        account_id: acc.account_id.clone(),
        name: acc.name.clone(),
        passkeys: acc
            .passkeys
            .iter()
            .filter(|_| whole)
            .map(|c| {
                let times = acc.passkey_times.get(&c.id);
                AccountPasskey {
                    id: c.id.clone(),
                    sign_count: c.sign_count,
                    label: acc.passkey_labels.get(&c.id).cloned(),
                    // When it was added and last signed in (Unix seconds);
                    // `null`: before the node kept it.
                    added_at: times.and_then(|t| t.added_at),
                    last_sign_in_at: times.and_then(|t| t.last_sign_in_at),
                }
            })
            .collect(),
        orgs,
        via: if p.api_key.is_some() {
            "apiKey"
        } else {
            "session"
        }
        .to_owned(),
        // The passkey (device) this session was opened with.
        passkey_id: p.session.as_ref().and_then(|s| s.passkey.clone()),
        // The package a frontend's session is bound to, and the registered
        // origin that opened it.
        app: p.bound_app().map(str::to_owned),
        origin: p.session.as_ref().and_then(|s| s.origin.clone()),
        // Whether a recovery code is set (`/auth/recovery`); never the code.
        recovery_code: recovery,
        // A recovery under way (`/auth/recovery/start`), which a passkey of
        // this account cancels (`/auth/recovery/cancel`) before `readyAt`.
        recovery_pending: pending,
        // Changes that wait (`/auth/changes/{cancel,finish}`), which every signed-in device
        // sees as it sees `recoveryPending`.
        pending_changes: changes.iter().map(PendingChangeView::from).collect(),
    }))
}

/// Closed: a field the node does not read (such as the `pipelines` scope of earlier releases)
/// is refused rather than dropped, which would widen the key.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ApiKeyBody {
    #[serde(default)]
    label: String,
    #[serde(default)]
    apps: Option<Vec<String>>,
    /// A package key: every instance of this package, and the making of more.
    #[serde(default)]
    package: Option<String>,
    /// With `package`: only in this organization.
    #[serde(default)]
    org: Option<String>,
    #[serde(default)]
    methods: Option<Vec<String>>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    allow_confirm: bool,
    #[serde(default)]
    ttl_secs: Option<u64>,
    /// An upgrade key: upgrades this app, and nothing else.
    #[serde(default)]
    upgrades: Option<UpgradesBody>,
    /// Confirm calls approved with the key, in one passkey prompt.
    #[serde(default)]
    then: Vec<crate::types::KeyFollowUp>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// An upgrade key's scope as asked: the app, and the package whose signed
/// releases it may move the app to (default: the package the app runs).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpgradesBody {
    app: String,
    #[serde(default)]
    package: Option<String>,
}

/// The scope an upgrade key asked for `body` gets, its proof key left for
/// the key it is made with: the app (by id or context id), its package by
/// default, and that package's pinned signer as the log holds it now. Every refusal reads as a
/// missing app to an account that does not reach it.
async fn upgrade_scope(
    node: &Node,
    account: &str,
    body: &UpgradesBody,
) -> Result<crate::types::UpgradeScope, ApiError> {
    let app = node.app(&node.canonical_app_id(&body.app)).await?;
    let scope = scope_of(node, account, body, &app).await;
    scope.map_err(|e| super::apps::hidden_from(node, &app, Some(account), e))
}

async fn scope_of(
    node: &Node,
    account: &str,
    body: &UpgradesBody,
    app: &crate::types::AppRecord,
) -> Result<crate::types::UpgradeScope, ApiError> {
    let package = body
        .package
        .clone()
        .or_else(|| node.release_of_app(app).map(|r| r.at.package))
        .ok_or_else(|| {
            ApiError::bad_request(
                "NOT_A_PACKAGE",
                "an upgrade key needs an app that runs a signed package",
            )
        })?;
    // A package with no release the account may use answers as a missing one.
    let signer = node
        .sys(|s| {
            s.package_used(&package, account, false)
                .map(|p| p.signer_id.clone())
        })
        .ok_or_else(|| ApiError::not_found("no such package"))?;
    let standing = node.standing(&app.org, &[account]).await?;
    if !node.sys(|s| s.approves_upgrades_at(standing.as_deref(), account)) {
        return Err(ApiError::forbidden(
            "an upgrade key is made by an owner or admin of the app's organization, who approve its upgrades",
        ));
    }
    Ok(crate::types::UpgradeScope {
        app: app.app_id.clone(),
        package,
        signer,
        proof_key: String::new(),
    })
}

/// The longest an API key lives.
const MAX_API_KEY_TTL: u64 = 365 * 24 * 3600;

/// `400 BAD_FOLLOW_UP`: a `then` the key cannot be made with.
fn bad_follow_up(message: &str) -> ApiError {
    ApiError::bad_request("BAD_FOLLOW_UP", message)
}

/// The follow-ups `body` asks for, each judged as `POST /apps/{app}/intents`
/// judges its caller, and refused unless it is a confirm method of an app in
/// the key's own `apps`. The app ids are canonical; the arguments as sent.
async fn follow_ups(
    node: &Node,
    headers: &HeaderMap,
    body: &ApiKeyBody,
) -> Result<Vec<crate::types::KeyFollowUp>, ApiError> {
    if body.then.is_empty() {
        return Ok(Vec::new());
    }
    if body.then.len() > MAX_KEY_FOLLOW_UPS {
        return Err(bad_follow_up(&format!(
            "a key takes at most {MAX_KEY_FOLLOW_UPS} follow-ups"
        )));
    }
    follow_ups_fit(&body.then)?;
    if body.upgrades.is_some() {
        return Err(bad_follow_up("an upgrade key takes no follow-ups"));
    }
    let Some(apps) = &body.apps else {
        return Err(bad_follow_up(
            "follow-ups need a key scoped to apps: name them in `apps`",
        ));
    };
    let mut out = Vec::with_capacity(body.then.len());
    for f in &body.then {
        super::calls::not_reserved(&f.method)?;
        let app_id = node.canonical_app_id(&f.app);
        if !apps.contains(&app_id) {
            return Err(bad_follow_up(&format!(
                "{} is not one of the key's apps",
                f.app
            )));
        }
        let app = node.app(&app_id).await?;
        let p = gate(node, headers, &app, &f.method, true).await?;
        if read_only_in(node, &app, p.caller.account()) {
            return Err(ApiError::forbidden("read-only in this team"));
        }
        crate::types::require_app_component(&app)?;
        let confirm = node
            .prepared_for(&node.running_bundle(&app))
            .await?
            .abi
            .methods
            .get(&f.method)
            .is_some_and(takes_follow_up);
        if !confirm {
            return Err(bad_follow_up(&format!(
                "{} is not a confirm method of {}",
                f.method, f.app
            )));
        }
        if !names_key(&f.args) {
            return Err(bad_follow_up(&format!(
                "a follow-up must name the new key: {} on {} has no `{KEY_PLACEHOLDER}`",
                f.method, f.app
            )));
        }
        out.push(crate::types::KeyFollowUp {
            app: app_id,
            ..f.clone()
        });
    }
    Ok(out)
}

/// Whether some string value of `args` is exactly [`KEY_PLACEHOLDER`].
fn names_key(args: &Value) -> bool {
    match args {
        Value::String(s) => s == KEY_PLACEHOLDER,
        Value::Array(items) => items.iter().any(names_key),
        Value::Object(fields) => fields.values().any(names_key),
        _ => false,
    }
}

/// `413 ARGS_TOO_LARGE` for follow-ups past [`MAX_KEY_FOLLOW_UP_BYTES`] as JSON.
fn follow_ups_fit(then: &[crate::types::KeyFollowUp]) -> Result<(), ApiError> {
    if serde_json::to_vec(then).map_or(usize::MAX, |b| b.len()) > MAX_KEY_FOLLOW_UP_BYTES {
        return Err(ApiError::new(
            413,
            "ARGS_TOO_LARGE",
            &format!("follow-ups are limited to {MAX_KEY_FOLLOW_UP_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// Whether a follow-up may name `m`: a confirm method a client calls and that
/// applies in its own entry (an action answers before it runs).
fn takes_follow_up(m: &calimero_app_host::MethodAbi) -> bool {
    m.confirm
        && m.kind == calimero_app_host::MethodKind::Call
        && !m.compute_result
        && !m.action_only
}

/// What a follow-up's app entry logs as its consent: which approval it ran under,
/// its place and its salt (so the app's auditors can check its `argsHash`),
/// never the approval itself.
fn follow_up_consent(approval: &Value, index: usize, salt: &str) -> Result<Value, ApiError> {
    let used = serde_json::from_value::<crate::proof::Consent>(approval.clone())
        .ok()
        .and_then(|c| c.used().ok())
        .ok_or_else(|| ApiError::internal("the approval is not a consent"))?;
    Ok(json!({ "followUpOf": used, "index": index, "salt": salt }))
}

/// What a key's challenge keeps for its retry (`Pending::Confirm::carry`): the
/// key, and with follow-ups each one's salt. A plain key's is the key alone, as
/// before follow-ups.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum KeyCarry {
    Key(String),
    WithSalts { key: String, salts: Vec<String> },
}

/// A follow-up as it runs: the call, its salt, and what the consent states of it.
struct Approved {
    call: crate::types::KeyFollowUp,
    salt: String,
    stated: crate::types::SignedFollowUp,
}

/// `then` with the salts the challenge carries, one each; another count, or a
/// salt that is not [`FOLLOW_UP_SALT_BYTES`] of base64url, is a different approval.
fn approved(
    then: Vec<crate::types::KeyFollowUp>,
    salts: &[String],
) -> Result<Vec<Approved>, ApiError> {
    let wrong =
        || ApiError::bad_request("WRONG_CHALLENGE", "the approval was for a different call");
    if then.len() != salts.len() {
        return Err(wrong());
    }
    then.into_iter()
        .zip(salts)
        .map(|(call, salt)| {
            let bytes = calimero_identity::from_b64url(salt)
                .ok()
                .filter(|b| b.len() == FOLLOW_UP_SALT_BYTES)
                .ok_or_else(wrong)?;
            Ok(Approved {
                stated: call.signed(&bytes),
                salt: salt.clone(),
                call,
            })
        })
        .collect()
}

/// What the key's consent states of `approved`.
fn stated(approved: &[Approved]) -> Vec<crate::types::SignedFollowUp> {
    approved.iter().map(|a| a.stated.clone()).collect()
}

/// `follow_ups` as signed for the key `key_id`: every string value that is
/// exactly [`KEY_PLACEHOLDER`] becomes `key:<key_id>`.
fn for_key(
    follow_ups: &[crate::types::KeyFollowUp],
    key_id: &str,
) -> Vec<crate::types::KeyFollowUp> {
    fn substitute(v: &mut Value, principal: &str) {
        match v {
            Value::String(s) if s == KEY_PLACEHOLDER => principal.clone_into(s),
            Value::Array(items) => items.iter_mut().for_each(|i| substitute(i, principal)),
            Value::Object(fields) => fields.values_mut().for_each(|f| substitute(f, principal)),
            _ => {}
        }
    }
    let principal = format!("key:{key_id}");
    follow_ups
        .iter()
        .map(|f| {
            let mut f = f.clone();
            substitute(&mut f.args, &principal);
            f
        })
        .collect()
}

/// Whether a call that answered `e` may still have applied: a node that
/// failed or timed out, a leader race, a forward that got no answer.
fn outcome_unknown(e: &ApiError) -> bool {
    e.status >= 500
}

/// `422 FOLLOW_UP_FAILED`: follow-up `index` answered `e`, so no key was made;
/// the ones before it applied (`applied`), and it may have (`unknown`) when
/// its answer could not say.
pub(super) fn follow_up_failed(
    index: usize,
    f: &crate::types::KeyFollowUp,
    e: &ApiError,
) -> ApiError {
    let unknown: Vec<usize> = if outcome_unknown(e) {
        vec![index]
    } else {
        Vec::new()
    };
    ApiError::new(
        422,
        "FOLLOW_UP_FAILED",
        &format!(
            "follow-up {index} ({} on {}) failed, so the key was not created: {}",
            f.method, f.app, e.message
        ),
    )
    .with_details(json!({
        "index": index,
        "app": f.app,
        "method": f.method,
        "error": e,
        "applied": (0..index).collect::<Vec<_>>(),
        "unknown": unknown,
    }))
}

/// The idempotency key follow-up `index` of `key_id` runs under: its arguments'
/// hash in it, so a key another session took cannot stand for this call.
fn follow_up_key(key_id: &str, index: usize, f: &crate::types::SignedFollowUp) -> String {
    format!(
        "{}{key_id}:{index}:{}",
        crate::idempotency::FOLLOW_UP_KEY_PREFIX,
        f.args_hash
    )
}

/// What a key write that failed after `applied` follow-ups answers: whether the
/// write may still land (`keyWrite: unknown`, a 5xx) or was refused.
fn key_write_failed(e: ApiError, applied: usize) -> ApiError {
    if applied == 0 {
        return e;
    }
    let outcome = if outcome_unknown(&e) {
        "unknown"
    } else {
        "refused"
    };
    let e = super::orgs::with_detail(e, "applied", json!((0..applied).collect::<Vec<_>>()));
    super::orgs::with_detail(e, "keyWrite", json!(outcome))
}

/// What a key made with `follow_ups` answers when its task ended without an
/// answer: any of its follow-ups and the key itself may have applied.
fn interrupted(follow_ups: usize) -> ApiError {
    ApiError::internal(
        "making the key stopped before it answered: list the account's keys, revoke one you do not want, and check the apps",
    )
    .with_details(json!({
        "applied": [],
        "unknown": (0..follow_ups).collect::<Vec<_>>(),
        "keyWrite": "unknown",
    }))
}

/// Run the approved follow-ups in order as `p`, each under an idempotency key
/// of its own, so one sent again after an unknown outcome replays; stop at the
/// first that fails. Each answer carries the call's receipt, as `/intents` does.
async fn run_follow_ups(
    node: &Node,
    p: &Principal,
    then: &[Approved],
    key_id: &str,
    approval: &Value,
) -> Result<Vec<Value>, ApiError> {
    let mut results = Vec::with_capacity(then.len());
    for (index, a) in then.iter().enumerate() {
        let f = &a.call;
        let consent = follow_up_consent(approval, index, &a.salt)?;
        let key = follow_up_key(key_id, index, &a.stated);
        let mut tries = 1;
        let answer = loop {
            match super::calls::call_consented(node, p, f, key.clone(), consent.clone()).await {
                Err(e) if outcome_unknown(&e) && tries < MAX_FOLLOW_UP_TRIES => {
                    tries += 1;
                    tokio::time::sleep(FOLLOW_UP_RETRY_WAIT).await;
                }
                other => break other,
            }
        };
        let (log_index, result) = answer.map_err(|e| follow_up_failed(index, f, &e))?;
        let receipt = node.receipt(&f.app, log_index, &result);
        results.push(json!({ "index": index, "result": result, "receipt": receipt }));
    }
    Ok(results)
}

/// In `record.account`'s turn on this node: check its key quota again, run the
/// follow-ups, then write the key, so no other key of the account lands between.
async fn make_key(
    node: Arc<Node>,
    p: Principal,
    hash: String,
    record: ApiKeyRecord,
    consent: Value,
    then: Vec<Approved>,
) -> Result<Vec<Value>, ApiError> {
    let _turn = node.api_key_turn(&record.account).await;
    // The last key this account made may have applied on the leader alone.
    if !node.sys_caught_up().await {
        return Err(ApiError::unavailable(
            "this node could not read the account's keys; the approval is spent: approve it again",
        ));
    }
    key_room(&node, &record.account).map_err(|e| ApiError {
        message: format!("{}; the approval is spent: approve it again", e.message),
        ..e
    })?;
    let follow_ups = stated(&then);
    let results = run_follow_ups(&node, &p, &then, &record.key_id, &consent).await?;
    let _ok = node
        .sys_write(&SystemCmd::CreateApiKey {
            hash,
            record,
            consent,
            then: follow_ups,
        })
        .await
        .map_err(|e| key_write_failed(e, then.len()))?;
    Ok(results)
}

/// `account`'s room for another key, judged as `CreateApiKey` judges it.
fn key_room(node: &Node, account: &str) -> Result<(), ApiError> {
    node.sys(|s| s.api_key_room(account))
        .map_err(crate::node::rejected)
}

/// Create an API key: the account's, approved with a passkey over the key's
/// record and hash (412 first). The first request makes the key, its id and
/// expiry and keeps them with the challenge; the retry logs what was
/// approved. A passkey session only: an API key cannot make another.
/// `then`: confirm calls the same passkey approves, run before the key is made.
///
/// Its follow-ups are judged as calls of their app are (`gate`, on the app's organization), so
/// a key with follow-ups goes whole to a replica of the first's app when this node holds no
/// copy of its organization (`relay::for_subject`), as that app's own routes do
/// ([An organization a node holds no copy of](https://calimero-network.github.io/core/protocol/reads/#an-organization-a-node-holds-no-copy-of)).
async fn apikey_create(
    State(node): State<Arc<Node>>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    let body: ApiKeyBody = match serde_json::from_slice(&bytes) {
        Ok(body) => body,
        Err(e) => return ApiError::bad_request("BAD_REQUEST", &e.to_string()).into_response(),
    };
    if let Some(first) = body.then.first() {
        let app = node.canonical_app_id(&first.app);
        if let Some(relayed) = super::relay::for_subject(
            &node,
            None,
            Some(&app),
            &method,
            &uri,
            &headers,
            bytes,
            false,
        )
        .await
        {
            return relayed;
        }
    }
    apikey_create_here(&node, &headers, body)
        .await
        .into_response()
}

/// Refuse a package key naming a package its account cannot use or an organization it is not in:
/// each reads as one that does not exist.
async fn package_key_usable(
    node: &Node,
    p: &Principal,
    record: &ApiKeyRecord,
) -> Result<(), ApiError> {
    let Some(package) = &record.package else {
        return Ok(());
    };
    node.require_features(&[crate::system::cluster_version::Feature::PackageKeys])
        .await?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let account = &record.account;
    let extra = node.release_org_view(package);
    let known = node.sys(|s| {
        s.newest_read_with(package, account, false, &extra)
            .is_some()
    });
    if !known {
        return Err(ApiError::not_found("no such package"));
    }
    if let Some(org) = &record.org {
        let standing = node.standing(org, &[account]).await?;
        if !standing.is_some_and(|o| o.role(account).is_some()) {
            return Err(ApiError::not_found("no such organization"));
        }
    }
    Ok(())
}

/// [`apikey_create`] on this node.
async fn apikey_create_here(node: &Arc<Node>, headers: &HeaderMap, body: ApiKeyBody) -> ApiResult {
    let (node, headers) = (Arc::clone(node), headers.clone());
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    // Before anything the limits name is looked up. Spec:
    // [Package keys](https://calimero-network.github.io/core/protocol/identities/#package-keys)
    crate::types::app_limits_fit(
        body.package.is_some(),
        body.org.is_some(),
        body.apps.is_some() || body.upgrades.is_some(),
    )
    .map_err(|e| ApiError::bad_request("BAD_PACKAGE_KEY", e))?;
    let follow_ups = follow_ups(&node, &headers, &body).await?;
    let (key, hash) = calimero_identity::new_api_key();
    // An upgrade key is made, and used, only by an owner or admin of the app's
    // organization, judged again where it applies.
    let upgrades = match &body.upgrades {
        Some(u) => {
            // Before the app is looked at: behind, this node says so of any.
            crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
            Some(upgrade_scope(&node, &account, u).await?)
        }
        None => None,
    };
    let with_key = |key: &str| {
        upgrades.clone().map(|u| crate::types::UpgradeScope {
            proof_key: crate::proof::api_key_public(key),
            ..u
        })
    };
    let record = ApiKeyRecord {
        key_id: typed_id::<8>(),
        account: account.clone(),
        label: body.label,
        apps: body.apps,
        package: body.package,
        org: body.org,
        methods: body.methods,
        legacy_pipelines: None,
        read_only: body.read_only,
        allow_confirm: body.allow_confirm,
        expires_at: now_secs()
            + body
                .ttl_secs
                .unwrap_or(MAX_API_KEY_TTL)
                .min(MAX_API_KEY_TTL),
        upgrades: with_key(&key),
    };
    package_key_usable(&node, &p, &record).await?;
    if let Some(scope) = &record.upgrades {
        node.sys(|s| s.upgrade_key_fits(&record, scope))
            .map_err(|e| ApiError::bad_request("BAD_UPGRADE_KEY", e))?;
    }
    let then = for_key(&follow_ups, &record.key_id);
    follow_ups_fit(&then)?;
    // Judged on both requests, so the retry runs no follow-up for a key
    // the log would refuse.
    key_room(&node, &account)?;
    let salts: Vec<String> = then
        .iter()
        .map(|_| b64url(&random::<FOLLOW_UP_SALT_BYTES>()))
        .collect();
    let shown = approved(then.clone(), &salts)?;
    let args = crate::system::api_key_args(&hash, &record, &stated(&shown));
    let carry = if salts.is_empty() {
        KeyCarry::Key(key)
    } else {
        KeyCarry::WithSalts { key, salts }
    };
    let c = consent_minted(
        &node,
        &p,
        &format!("account:{account}"),
        "__create_api_key",
        &args,
        serde_json::to_value(carry).ok(),
        body.confirm,
    )
    .await
    .map_err(|e| match e.code.as_str() {
        // The 412 shows the calls the passkey approves, with the key's id in them.
        "CONFIRM_REQUIRED" if !then.is_empty() => super::orgs::with_detail(e, "then", json!(then)),
        _ => e,
    })?;
    // The retry logs the key the approval names, made by the first request;
    // its scope must be the one this request asks for.
    let (key, salts) = match c.carry.clone().map(serde_json::from_value::<KeyCarry>) {
        Some(Ok(KeyCarry::Key(key))) => (key, Vec::new()),
        Some(Ok(KeyCarry::WithSalts { key, salts })) => (key, salts),
        _ => {
            return Err(ApiError::bad_request(
                "WRONG_CHALLENGE",
                "not an API key approval",
            ))
        }
    };
    let hash = calimero_identity::api_key_hash(&key);
    let signed = |f: &str| c.args.get(f).cloned().unwrap_or(Value::Null);
    let record = ApiKeyRecord {
        key_id: signed("keyId").as_str().unwrap_or_default().to_owned(),
        expires_at: signed("expiresAt").as_u64().unwrap_or_default(),
        upgrades: with_key(&key),
        ..record
    };
    let then = approved(for_key(&follow_ups, &record.key_id), &salts)?;
    if crate::system::api_key_args(&hash, &record, &stated(&then)) != c.args
        || record.expires_at > now_secs() + MAX_API_KEY_TTL
    {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "the approval was for a different call",
        ));
    }
    let key_id = record.key_id.clone();
    // The calls first: one that fails leaves no key, and those before it name
    // a key id that never exists. In a task of its own, so a caller that
    // disconnects does not stop it between a committed call and the key.
    let made = make_key(Arc::clone(&node), p, hash, record, c.consent, then);
    let count = follow_ups.len();
    let results = tokio::spawn(made).await.map_err(|_| interrupted(count))??;
    Ok(Json(json!(ApiKeyMade {
        key_id,
        key,
        then: results
    })))
}

async fn apikey_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<ApiKeyList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let account = holder(&node, &headers).await?.account()?;
    let mut keys: Vec<ApiKeyRecord> = node.sys(|s| {
        s.accounts
            .api_keys
            .values()
            .filter(|k| k.account == account)
            .cloned()
            .collect()
    });
    keys.sort_by(|a, b| a.key_id.cmp(&b.key_id));
    let (items, next) = report::page_of(keys, after.as_deref(), limit, |k| k.key_id.clone());
    Ok(Json(ApiKeyList { items, next }))
}

/// Revoke an API key: the account's, approved with a passkey (412 first;
/// the retry's JSON body carries `confirm`).
async fn apikey_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    // Asked before the passkey: a key the account does not have is not one
    // to approve revoking.
    let theirs = node.sys(|s| {
        s.accounts
            .api_keys
            .values()
            .any(|k| k.key_id == key_id && k.account == account)
    });
    if !theirs {
        return Err(ApiError::not_found("no such key"));
    }
    let consent = consent(
        &node,
        &p,
        &format!("account:{account}"),
        "__revoke_api_key",
        &json!({ "keyId": key_id }),
        body.and_then(|Json(b)| b.confirm),
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::RevokeApiKey {
            key_id,
            actor: account,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub(super) struct AliasBody {
    app: String,
}

/// Name an app for this account (an alias).
async fn alias_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(alias): Path<String>,
    Json(body): Json<AliasBody>,
) -> ApiResult {
    let p = signed_in(&node, &headers).await?;
    p.settings_write()?;
    let account = p.account()?;
    // Before the app is looked at: behind, this node says so of any.
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let app = node.canonical_app_id(&body.app);
    let rec = node.app(&app).await?;
    p.within(&node, &rec)?;
    p.within_alias(&node, &account, &alias)?;
    // An alias opens nothing, so this copy may allow it; it refuses only as of now, as the
    // access may be a moment old.
    if !reaches(&node, &rec, Some(&account), None) {
        let now = node.app_now(&app, &[&account]).await;
        let (now, org) =
            now.map_err(|e| super::apps::hidden_from(&node, &rec, Some(&account), e))?;
        if !node.sys(|s| s.may_reach(&now, Some(&account), org.as_deref())) {
            return Err(ApiError::not_found("no such app"));
        }
    }
    let _ok = node
        .sys_write(&SystemCmd::SetAlias {
            account,
            alias,
            app: Some(app),
        })
        .await?;
    Ok(Json(json!({})))
}

async fn alias_delete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(alias): Path<String>,
) -> ApiResult {
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    p.settings_write()?;
    let account = p.account()?;
    p.within_alias(&node, &account, &alias)?;
    let _ok = node
        .sys_write(&SystemCmd::SetAlias {
            account,
            alias,
            app: None,
        })
        .await?;
    Ok(Json(json!({})))
}

async fn alias_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(alias): Path<String>,
) -> ApiResult<Json<AliasView>> {
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    let app = node
        .sys(|s| {
            s.accounts
                .records
                .get(&account)?
                .aliases
                .get(&alias)
                .cloned()
        })
        .ok_or_else(|| ApiError::not_found("no such alias"))?;
    Ok(Json(AliasView { alias, app_id: app }))
}

async fn alias_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<AliasList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    let aliases = node.sys(|s| {
        s.accounts
            .records
            .get(&account)
            .map(|a| a.aliases.clone())
            .unwrap_or_default()
    });
    let (items, next) =
        report::page_of(aliases, after.as_deref(), limit, |(alias, _)| alias.clone());
    let items = items
        .into_iter()
        .map(|(alias, app_id)| AliasView { alias, app_id })
        .collect();
    Ok(Json(AliasList { items, next }))
}

#[derive(Deserialize)]
pub(super) struct PasskeyLabelBody {
    label: String,
}

/// Name one of the caller's passkeys (a device label).
async fn passkey_label(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(cred): Path<String>,
    Json(body): Json<PasskeyLabelBody>,
) -> ApiResult {
    let account = holder(&node, &headers).await?.account()?;
    let _ok = node
        .sys_write(&SystemCmd::SetPasskeyLabel {
            account,
            credential: cred,
            label: body.label,
        })
        .await?;
    Ok(Json(json!({})))
}

/// What the caller's account uses, against the cluster's quotas, and what today's
/// runs of the apps it is the developer of used: fuel and writes,
/// summed over the component apps billed to `account:{id}` as their developer
/// (`usage::developer`), on the UTC day of the node's app time. An organization's
/// are the organization's (`GET /orgs/{org}/usage`). Sums of 64-bit counters are
/// decimal strings: `bundleBytes`, `developerFuelToday`, `developerWritesToday`.
async fn usage(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult<Json<AccountUsage>> {
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    let today = node
        .developer_usage_today(&crate::usage::account_payer(&account))
        .await;
    let out = node.sys(|s| AccountUsage {
        apps: s
            .apps
            .records
            .values()
            .filter(|a| a.owner == account)
            .count(),
        bundle_bytes: s
            .packages
            .bundles
            .values()
            .filter(|b| b.uploaded_by == account)
            .map(|b| b.size)
            .sum::<u64>()
            .to_string(),
        api_keys: s
            .accounts
            .api_keys
            .values()
            .filter(|k| k.account == account)
            .count(),
        orgs_owned: s
            .orgs
            .records
            .values()
            .filter(|o| o.role(&account) == Some(OrgRole::Owner))
            .count(),
        file_bytes: s
            .orgs
            .records
            .values()
            .filter(|o| o.role(&account).is_some() && p.reads_org(s, o))
            .map(|o| o.org_id.clone())
            .chain([format!("account:{account}")])
            .map(|payer| {
                let bytes = s.file_bytes(&payer);
                (payer, bytes)
            })
            .collect(),
        quotas: s.fleet.quotas.clone(),
        developer_fuel_today: today.fuel.to_string(),
        developer_writes_today: today.writes.to_string(),
    });
    Ok(Json(out))
}

/// The signed-in account's own apps (outside any organization), whose
/// release approvals and upgrades are its own: as [`org_apps`].
async fn account_apps(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let p = signed_in(&node, &headers).await?;
    p.beyond_methods()?;
    let account = p.account()?;
    let (limit, after) = (q.limit()?, q.after()?);
    Ok(Json(json!(
        scope_report(&node, &p, &account, None, after.as_deref(), limit).await
    )))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/auth/passkey/register/begin", post(register_begin))
        .route("/auth/passkey/register/finish", post(register_finish))
        .route("/auth/passkey/login/begin", post(login_begin))
        .route("/auth/passkey/login/finish", post(login_finish))
        // Anyone may begin these, so their bodies stay small (the router's
        // own limit, inside which this one applies, is the sealed envelope's).
        .route_layer(axum::extract::DefaultBodyLimit::max(
            MAX_PASSKEY_CEREMONY_BYTES,
        ))
        .route("/auth/passkeys/add/begin", post(passkey_add_begin))
        .route("/auth/passkeys/add/finish", post(passkey_add_finish))
        .route(
            "/auth/passkeys/{cred}",
            post(passkey_label).delete(passkey_remove),
        )
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/auth/logout-all", post(logout_all))
        .route("/auth/sessions", get(sessions_list))
        .route("/auth/sessions/{session}", delete(session_revoke))
        .route("/auth/activity", get(activity_list))
        .route("/auth/me", get(me))
        .route("/auth/apps", get(account_apps))
        .route("/auth/usage", get(usage))
        .route("/auth/aliases", get(alias_list))
        .route(
            "/auth/aliases/{alias}",
            get(alias_get).put(alias_set).delete(alias_delete),
        )
        .route("/auth/apikeys", post(apikey_create).get(apikey_list))
        .route("/auth/apikeys/{key}", delete(apikey_revoke))
}

#[cfg(test)]
mod tests {
    use calimero_app_host::{MethodAbi, MethodKind};

    use super::*;

    fn method(kind: MethodKind, confirm: bool) -> MethodAbi {
        MethodAbi {
            kind,
            confirm,
            public: false,
            every: None,
            allow_system: false,
            allow_apps: Vec::new(),
            action_only: false,
            compute_result: false,
            subscribable: false,
            accepts_body: false,
            visitor_body: None,
            job_delivery: false,
            public_view: false,
            watch_interval: None,
            rate: None,
        }
    }

    fn live_session(n: u64, expires_at: u64) -> RefreshRecord {
        serde_json::from_value(json!({
            "account": "ada", "session": format!("s{n:04}"), "expiresAt": expires_at, "openedAt": n,
        }))
        .unwrap()
    }

    #[test]
    fn the_listed_sessions_are_the_newest_opened_however_often_others_refresh() {
        let mut s = SystemState::default();
        let total = MAX_SESSIONS_LISTED as u64 + 20;
        for n in 1..=total {
            let _new = s
                .sessions
                .refresh
                .insert(format!("h{n}"), live_session(n, 1_000 + n));
        }
        let listed = |s: &SystemState| -> Vec<String> {
            let mut v = account_sessions(s, "ada", None, 0);
            v.sort_by_key(session_key);
            v.into_iter().map(|v| v.session).collect()
        };
        let before = listed(&s);
        assert_eq!(before.len(), MAX_SESSIONS_LISTED);
        // The oldest session refreshes: its token expires last now.
        let _new = s
            .sessions
            .refresh
            .insert("h1-again".into(), live_session(1, 9_999));
        assert_eq!(listed(&s), before);
    }

    /// Only a confirm call that applies in its own entry: an action answers
    /// before it runs, so a later failure could not undo the key.
    fn approval(at: u64, subject: &str) -> crate::types::ActivityEntry {
        crate::types::ActivityEntry {
            at,
            passkey: "pk".to_owned(),
            what: crate::types::Activity::Approval {
                method: "__m".to_owned(),
                subject: subject.to_owned(),
            },
        }
    }

    fn subjects(page: &[ActivityView]) -> Vec<String> {
        page.iter().filter_map(|v| v.subject.clone()).collect()
    }

    /// Every page of `log` from the cursor `after`, one entry each.
    fn rest(
        log: &std::collections::VecDeque<crate::types::ActivityEntry>,
        mut after: Option<String>,
    ) -> Vec<String> {
        let mut seen = Vec::new();
        loop {
            let key = after.as_deref().map(|c| report::key_of(c).unwrap());
            let (page, next) = activity_page(log, key.as_deref(), 1);
            seen.extend(subjects(&page));
            match next {
                Some(n) => after = Some(n),
                None => return seen,
            }
        }
    }

    #[test]
    fn activity_pages_hold_when_the_oldest_entries_are_dropped_between_calls() {
        let mut log = std::collections::VecDeque::new();
        for i in 0..crate::types::ROUTINE_KEPT {
            crate::types::record_activity(&mut log, approval(1000, &format!("s{i:03}")));
        }
        let (first, next) = activity_page(&log, None, 2);
        let mut seen = subjects(&first);
        crate::types::record_activity(&mut log, approval(1000, "fresh"));
        seen.extend(rest(&log, next));
        let got: std::collections::BTreeSet<_> = seen.iter().cloned().collect();
        assert_eq!(got.len(), seen.len(), "a repeat: {seen:?}");
        let kept: Vec<String> = (1..crate::types::ROUTINE_KEPT)
            .map(|i| format!("s{i:03}"))
            .collect();
        for s in kept {
            assert!(seen.contains(&s), "skipped {s}");
        }
    }

    #[test]
    fn activity_pages_hold_when_an_entry_is_added_between_calls() {
        let mut log = std::collections::VecDeque::new();
        for i in 0..5 {
            crate::types::record_activity(&mut log, approval(1000, &format!("s{i}")));
        }
        let (first, next) = activity_page(&log, None, 2);
        let mut seen = subjects(&first);
        crate::types::record_activity(&mut log, approval(1000, "fresh"));
        seen.extend(rest(&log, next));
        let before: std::collections::BTreeSet<_> = (0..5).map(|i| format!("s{i}")).collect();
        let got: std::collections::BTreeSet<_> = seen.iter().cloned().collect();
        assert_eq!(got.len(), seen.len(), "a repeat: {seen:?}");
        assert!(before.is_subset(&got), "a skip: {seen:?}");
    }

    #[test]
    fn a_follow_up_is_a_confirm_call_a_client_makes() {
        assert!(takes_follow_up(&method(MethodKind::Call, true)));
        assert!(!takes_follow_up(&method(MethodKind::Call, false)));
        assert!(!takes_follow_up(&method(
            MethodKind::Action { wall_secs: 10 },
            true
        )));
        assert!(!takes_follow_up(&method(MethodKind::View, true)));
        let action_only = MethodAbi {
            action_only: true,
            ..method(MethodKind::Call, true)
        };
        assert!(!takes_follow_up(&action_only));
        let compute_result = MethodAbi {
            compute_result: true,
            ..method(MethodKind::Call, true)
        };
        assert!(!takes_follow_up(&compute_result));
    }

    /// A call that failed or timed out on a node may have applied: it is sent
    /// again and, if still unknown, reported as such, never as not applied.
    #[test]
    fn a_follow_up_whose_answer_could_not_say_is_reported_unknown() {
        let f = crate::types::KeyFollowUp {
            app: "a".into(),
            method: "m".into(),
            args: Value::Null,
        };
        let refused = ApiError::new(422, "APP_ERROR", "the app refused the call");
        let failed = follow_up_failed(1, &f, &refused);
        assert_eq!(
            (&failed.details["applied"], &failed.details["unknown"]),
            (&json!([0]), &json!([]))
        );
        let unanswered = ApiError::unavailable("the call raced a leader change");
        let failed = follow_up_failed(1, &f, &unanswered);
        assert_eq!(
            (&failed.details["applied"], &failed.details["unknown"]),
            (&json!([0]), &json!([1]))
        );
        assert!(outcome_unknown(&crate::node::timeout_error()));
        assert!(!outcome_unknown(&ApiError::forbidden("read-only")));
    }

    /// Each follow-up takes one salt of exactly its size, else the approval is
    /// another's.
    #[test]
    fn a_follow_ups_salt_is_its_exact_size() {
        let call = || crate::types::KeyFollowUp {
            app: "a".into(),
            method: "m".into(),
            args: json!({ "p": "key:k" }),
        };
        let salt = |n: usize| b64url(&vec![7; n]);
        assert!(approved(vec![call()], &[salt(FOLLOW_UP_SALT_BYTES)]).is_ok());
        for wrong in [
            vec![salt(FOLLOW_UP_SALT_BYTES - 1)],
            vec![salt(FOLLOW_UP_SALT_BYTES + 1)],
            vec![String::new()],
            vec!["not base64url!".to_owned()],
            vec![],
        ] {
            let e = approved(vec![call()], &wrong).err().map(|e| e.code);
            assert_eq!(e.as_deref(), Some("WRONG_CHALLENGE"), "{wrong:?}");
        }
    }

    /// A key write that failed after follow-ups ran says which applied and
    /// whether the key may still land; a task that ended unanswered says
    /// nothing is known.
    #[test]
    fn a_key_write_after_follow_ups_says_what_is_known() {
        let stalled = follow_up_details(key_write_failed(
            ApiError::unavailable("the system group did not commit this write"),
            2,
        ));
        assert_eq!(stalled, (json!([0, 1]), Value::Null, json!("unknown")));
        let refused = follow_up_details(key_write_failed(
            ApiError::new(429, "QUOTA_EXCEEDED", "quota exceeded: API keys"),
            1,
        ));
        assert_eq!(refused, (json!([0]), Value::Null, json!("refused")));
        let plain = key_write_failed(ApiError::unavailable("x"), 0);
        assert!(plain.details.is_null());
        let gone = interrupted(2);
        assert_eq!(gone.message, interrupted(2).message);
        assert_eq!(
            follow_up_details(gone),
            (json!([]), json!([0, 1]), json!("unknown"))
        );
    }

    fn follow_up_details(e: ApiError) -> (Value, Value, Value) {
        (
            e.details["applied"].clone(),
            e.details["unknown"].clone(),
            e.details["keyWrite"].clone(),
        )
    }

    /// An app's log names the approval a follow-up ran under, never the
    /// assertion, the key's hash or the other calls.
    #[test]
    fn a_follow_ups_app_entry_logs_only_which_approval_it_ran_under() {
        let mut pk =
            calimero_identity::testing::SoftAuthenticator::new("localhost", "https://localhost");
        let statement = crate::proof::Statement::new(
            "account:a",
            "__create_api_key",
            &json!({ "hash": "h", "then": [{ "app": "x", "method": "m", "args": { "s": 1 } }] }),
        );
        let consent = crate::proof::Consent {
            assertion: pk.assert(&statement.challenge().unwrap()),
            statement,
            at: 1,
        };
        let logged =
            follow_up_consent(&serde_json::to_value(&consent).unwrap(), 2, "c2FsdA").unwrap();
        assert_eq!(
            logged,
            json!({ "followUpOf": consent.used().unwrap(), "index": 2, "salt": "c2FsdA" })
        );
    }
}

/// A WebAuthn ceremony begun: its challenge id, and the options to hand the browser as they
/// are (`navigator.credentials.create` or `.get`; WebAuthn's shape, not this API's).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PasskeyChallenge {
    pub(super) challenge_id: String,
    pub(super) options: Value,
}

/// A passkey added to the account.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PasskeyAdded {
    credential_id: String,
}

/// `GET /auth/sessions`: the account's live sessions, newest opened first.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SessionList {
    items: Vec<SessionView>,
    next: Option<String>,
}

/// One live session: its passkey, the package and origin it is bound to, when it opened
/// (`null`: before the node kept it), when it was last active and whether it is the caller's.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionView {
    session: String,
    passkey: Option<String>,
    app: Option<String>,
    origin: Option<String>,
    opened_at: Option<u64>,
    last_active_at: u64,
    current: bool,
}

/// `GET /auth/activity`: what the account's passkeys did, newest first.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ActivityList {
    items: Vec<ActivityView>,
    next: Option<String>,
}

/// One activity entry: a sign-in, an approval or a change to the account's security, every key
/// present, those its kind does not have `null`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ActivityView {
    at: u64,
    passkey: String,
    kind: String,
    app: Option<String>,
    origin: Option<String>,
    method: Option<String>,
    subject: Option<String>,
    credential_id: Option<String>,
    change: Option<AccountChange>,
    ready_at: Option<u64>,
}

/// `GET /auth/me`: the caller's account, its passkeys and organizations, how the caller came
/// and its recovery state.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountView {
    account_id: String,
    name: String,
    passkeys: Vec<AccountPasskey>,
    orgs: Vec<AccountOrg>,
    via: String,
    passkey_id: Option<String>,
    app: Option<String>,
    origin: Option<String>,
    recovery_code: bool,
    recovery_pending: Option<crate::types::AccountRecoveryPending>,
    /// Left out when none, so an account with none answers as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_changes: Vec<PendingChangeView>,
}

/// A [`PendingChange`] as the API shows it: without a code's key, which only finishing the
/// change needs.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PendingChangeView {
    change: AccountChange,
    by: String,
    started_at: u64,
    ready_at: u64,
}

impl From<&PendingChange> for PendingChangeView {
    fn from(p: &PendingChange) -> Self {
        Self {
            change: p.change.clone(),
            by: p.by.clone(),
            started_at: p.started_at,
            ready_at: p.ready_at,
        }
    }
}

/// What starting a change that may wait answers: the change under way, none if it applied at once
/// ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ChangeStarted {
    /// Left out when the change applied at once, so the answer is the `{}` it was before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pending: Option<PendingChangeView>,
}

impl ChangeStarted {
    /// From the log's answer (`{ pending }` when it waits, else nothing).
    pub(super) fn from_answer(out: &Value) -> Self {
        Self {
            pending: out
                .get("pending")
                .and_then(|p| serde_json::from_value(p.clone()).ok()),
        }
    }
}

/// One passkey of an [`AccountView`]: its label, and when it was added and last signed in
/// (`null`: before the node kept it).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountPasskey {
    id: String,
    sign_count: u32,
    label: Option<String>,
    added_at: Option<u64>,
    last_sign_in_at: Option<u64>,
}

/// One organization of an [`AccountView`]: the caller's role, and whether it is a personal one.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountOrg {
    org_id: String,
    name: String,
    role: OrgRole,
    personal: bool,
}

/// `GET /auth/usage`: what the account uses against the quotas, and its developer usage today
/// (64-bit sums as decimal strings).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountUsage {
    apps: usize,
    bundle_bytes: String,
    api_keys: usize,
    orgs_owned: usize,
    file_bytes: BTreeMap<String, u64>,
    #[serde(serialize_with = "crate::system::Quotas::serialize_api")]
    quotas: crate::system::Quotas,
    developer_fuel_today: String,
    developer_writes_today: String,
}

/// `GET /auth/aliases`: the account's names for apps.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AliasList {
    items: Vec<AliasView>,
    next: Option<String>,
}

/// `GET /auth/aliases/{alias}`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AliasView {
    alias: String,
    app_id: String,
}

/// `POST /auth/apikeys`: the key, answered once, and what the calls made with it answered.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApiKeyMade {
    key_id: String,
    key: String,
    then: Vec<Value>,
}

/// `GET /auth/apikeys`: the account's keys, never a key itself.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ApiKeyList {
    items: Vec<ApiKeyRecord>,
    next: Option<String>,
}
