//! The API's routes for deployers and deployments.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;

/// How recently, in seconds, a member counts as active in a deployment's
/// customer counts (`activeMembers30d`): 30 days.
const ACTIVE_WINDOW_SECS: u64 = 30 * 24 * 60 * 60;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeployerBody {
    deployer: Deployer,
    /// RFC 3339: when the grant ends; absent, it does not.
    #[serde(default)]
    until: Option<String>,
    /// The operator's signature, once the node asked for it (`428`).
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
    /// The owner's passkey, once the node asked for it (`412`).
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ClusterOwnerBody {
    owner: Deployer,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// The deployer a `{key}` path names (`account:<id>`, `org:<id>`).
fn deployer_of(key: &str) -> Result<Deployer, ApiError> {
    Deployer::from_key(key).ok_or_else(|| {
        ApiError::bad_request("BAD_REQUEST", "a deployer is `account:<id>` or `org:<id>`")
    })
}

/// The organizations `account`'s standing is read from for the deployment
/// rules, from their own shards (`Node::deployment_standings`), as the map the
/// `_with` readers take.
async fn judged(
    node: &Node,
    account: &str,
    deployment: Option<&str>,
    also: &[&Deployer],
) -> std::collections::BTreeMap<crate::types::OrgId, crate::types::Org> {
    crate::system::SystemState::judged_orgs(
        node.deployment_standings(&[account], deployment, also)
            .await,
    )
}

/// Refused `403` once the cluster's owner grants its deployers: the
/// operator no longer may.
async fn operator_grants_deployers(node: &Node) -> Result<(), ApiError> {
    crate::node::require_caught_up(node.sys_fresh().await)?;
    if node.sys(|s| s.deployers_owner().is_some()) {
        return Err(ApiError::forbidden(
            "this cluster's owner grants its deployers, not its operator",
        ));
    }
    Ok(())
}

/// The account that may grant deployers as the cluster's owner, judged on
/// fresh state: `403` while the operator grants them, or for anyone not
/// acting for the owner.
async fn owner_granting(node: &Node, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = holder(node, headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let judged = judged(node, &account, None, &[]).await;
    node.sys(|s| match s.deployers_owner() {
        None => Err(ApiError::forbidden(
            "this cluster's operator grants its deployers",
        )),
        Some(owner) if s.acts_for_with(owner, &account, &judged) => Ok(()),
        Some(_) => Err(ApiError::forbidden(
            "only the cluster's owner grants its deployers",
        )),
    })?;
    Ok(p)
}

/// Let an account or organization install apps where deployments are
/// granted, signed with the operator key (`cluster / __grant_deployer /
/// { deployer, until }`), while the operator grants deployers.
async fn ops_deployer_grant(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<DeployerBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    let until = unix_secs(body.until.as_deref(), "until")?;
    operator_grants_deployers(&node).await?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__grant_deployer",
        &json!({ "deployer": body.deployer, "until": until }),
        body.operator_proof,
    )?;
    Ok(Json(
        node.sys_write(&SystemCmd::GrantDeployer {
            deployer: body.deployer,
            until,
            at: command_time(&node),
            actor: crate::system::OPERATOR.to_owned(),
            proof: Some(proof),
            consent: None,
            standings: Vec::new(),
        })
        .await?,
    ))
}

/// End a deployer's grant (`__revoke_deployer`, `{ deployer }`): it installs
/// nothing new; what it installed keeps running.
async fn ops_deployer_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(key): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult {
    operator(&node, &headers)?;
    let body = ops_proof_body::<OpsProofBody>(&body)?;
    let deployer = deployer_of(&key)?;
    operator_grants_deployers(&node).await?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__revoke_deployer",
        &json!({ "deployer": deployer }),
        body.operator_proof,
    )?;
    Ok(Json(
        node.sys_write(&SystemCmd::RevokeDeployer {
            deployer,
            at: command_time(&node),
            actor: crate::system::OPERATOR.to_owned(),
            proof: Some(proof),
            consent: None,
            standings: Vec::new(),
        })
        .await?,
    ))
}

/// Move the cluster's deployments from `open` to `granted`, once and for
/// good (`__deployments_granted`): an existing cluster need not be
/// recreated. The attested governance changes with it.
async fn ops_deployments_granted(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult {
    operator(&node, &headers)?;
    let body = ops_proof_body::<OpsProofBody>(&body)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    if node.sys(|s| s.governance().deployments == Deployments::Granted) {
        return Err(ApiError::conflict(
            "this cluster's deployments are granted already",
        ));
    }
    let proof = operator_proof(
        &node,
        "cluster",
        "__deployments_granted",
        &json!({}),
        body.operator_proof,
    )?;
    Ok(Json(
        node.sys_write(&SystemCmd::SetDeploymentsGranted { proof })
            .await?,
    ))
}

/// Name the cluster's owner, once, where governance says `deployers: owner`
/// (`__cluster_owner`, `{ owner }`): it grants deployers from then on.
async fn ops_cluster_owner(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<ClusterOwnerBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    node.sys(|s| {
        if s.governance().deployers != Deployers::Owner {
            return Err(ApiError::conflict(
                "this cluster was deployed with its deployers granted by its operator",
            ));
        }
        if s.deployments.cluster_owner.is_some() {
            return Err(ApiError::conflict("this cluster's owner is named already"));
        }
        Ok(())
    })?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__cluster_owner",
        &json!({ "owner": body.owner }),
        body.operator_proof,
    )?;
    Ok(Json(
        node.sys_write(&SystemCmd::SetClusterOwner {
            owner: body.owner,
            proof,
        })
        .await?,
    ))
}

/// The cluster's owner grants a deployer, with a passkey assertion over
/// `cluster / __grant_deployer / { deployer, until }` (a `412` asks for it).
async fn deployer_grant(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<DeployerBody>,
) -> ApiResult {
    let until = unix_secs(body.until.as_deref(), "until")?;
    let p = owner_granting(&node, &headers).await?;
    let consent = consent(
        &node,
        &p,
        "cluster",
        "__grant_deployer",
        &json!({ "deployer": body.deployer, "until": until }),
        body.confirm,
    )
    .await?;
    let actor = p.account()?;
    let standings = node.deployment_standings(&[&actor], None, &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::GrantDeployer {
            deployer: body.deployer,
            until,
            at: command_time(&node),
            actor,
            proof: None,
            consent: Some(consent),
            standings,
        })
        .await?,
    ))
}

/// The cluster's owner ends a deployer's grant, with a passkey assertion.
async fn deployer_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(key): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let deployer = deployer_of(&key)?;
    let p = owner_granting(&node, &headers).await?;
    let confirm = body.and_then(|Json(b)| b.confirm);
    let consent = consent(
        &node,
        &p,
        "cluster",
        "__revoke_deployer",
        &json!({ "deployer": deployer }),
        confirm,
    )
    .await?;
    let actor = p.account()?;
    let standings = node.deployment_standings(&[&actor], None, &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::RevokeDeployer {
            deployer,
            at: command_time(&node),
            actor,
            proof: None,
            consent: Some(consent),
            standings,
        })
        .await?,
    ))
}

/// Who may install apps here: the deployments rule, who grants deployers,
/// the owner and every grant. For the operator (its token) and for whoever
/// acts for the cluster's owner; the governance itself is public
/// (`GET /releases`, and every receipt key's attestation).
async fn deployer_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<DeployerList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    if operator(&node, &headers).is_err() {
        let p = signed_in(&node, &headers).await?;
        p.beyond_instance(&node)?;
        let account = p.account()?;
        let _caught_up = node.sys_fresh_from(p.sys_index).await;
        let judged = judged(&node, &account, None, &[]).await;
        let owner = node.sys(|s| {
            s.deployments
                .cluster_owner
                .as_ref()
                .is_some_and(|o| s.acts_for_with(o, &account, &judged))
        });
        if !owner {
            return Err(ApiError::forbidden(
                "only the cluster's operator and owner read its deployers",
            ));
        }
    } else {
        crate::node::require_caught_up(node.sys_fresh().await)?;
    }
    Ok(Json(node.sys(|s| {
        let g = s.governance();
        let (items, next) = report::page_of(
            s.deployments
                .deployers
                .iter()
                .map(|(key, grant)| DeployerGrantView {
                    key: key.clone(),
                    deployer: Deployer::from_key(key),
                    until: grant.until.map(crate::system::rfc3339),
                    until_secs: grant.until,
                    granted_at: crate::system::rfc3339(grant.granted_at),
                    granted_by: grant.granted_by.clone(),
                }),
            after.as_deref(),
            limit,
            |g: &DeployerGrantView| g.key.clone(),
        );
        DeployerList {
            deployments: g.deployments,
            deployers: g.deployers,
            owner: s.deployments.cluster_owner.clone(),
            items,
            next,
        }
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeploymentBody {
    name: String,
    owner: Deployer,
    /// The creator's passkey, once the node asked for it (`412`).
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// An offer of a deployment to another owner, or its acceptance, naming the receiver.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeploymentTransferBody {
    to: Deployer,
    /// The manager's passkey, once the node asked for it (`412`).
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// `POST /deployments/{id}/hub`: the instance to name the deployment's hub, `null` to clear it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeploymentHubBody {
    hub: Option<String>,
    /// The manager's passkey, once the node asked for it (`412`).
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OfferBody {
    app: String,
    package: String,
    version: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Deployment `id` for `account` to manage, judged on fresh state: `404`
/// when there is none, `403` unless the account acts for its owner. `p` made
/// the request's round (`Node::sys_fresh_from`).
async fn managed_deployment(node: &Node, p: &Principal, id: &str) -> Result<Deployment, ApiError> {
    let account = p.account()?;
    let account = account.as_str();
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let judged = judged(node, account, Some(id), &[]).await;
    node.sys(|s| {
        let d = s
            .deployments
            .records
            .get(id)
            .ok_or_else(|| ApiError::not_found("no such deployment"))?;
        if !s.acts_for_with(&d.owner, account, &judged) {
            return Err(ApiError::forbidden(
                "only the deployment's owner, or MANAGE_PACKAGE in its organization, manages it",
            ));
        }
        Ok(d.clone())
    })
}

/// A deployment as the owner it is offered to reads it before accepting: what it offers,
/// who runs it and until when the offer waits; never the accounts of the offering side.
fn offered_json(
    s: &crate::system::SystemState,
    d: &Deployment,
    t: &crate::system::PendingTransfer,
) -> OfferedDeployment {
    let (owner, owner_name) = s.deployer_named(&d.owner);
    OfferedDeployment {
        id: d.id.clone(),
        name: d.name.clone(),
        owner: owner.to_owned(),
        owner_name,
        apps: d
            .apps
            .iter()
            .map(|(app, o)| PublicDeploymentApp {
                app: app.clone(),
                package: o.package.clone(),
                version: o.version.clone(),
            })
            .collect(),
        to: t.to.clone(),
        offered_at: crate::system::rfc3339(t.offered_at),
        expires_at: crate::system::rfc3339(
            t.offered_at
                .saturating_add(crate::system::TRANSFER_TTL_SECS),
        ),
    }
}

/// A deployment as its managers read it.
fn deployment_json(node: &Node, s: &crate::system::SystemState, d: &Deployment) -> DeploymentView {
    DeploymentView {
        id: d.id.clone(),
        host: node.deployment_host(&d.id),
        name: d.name.clone(),
        owner: d.owner.clone(),
        apps: d
            .apps
            .iter()
            .map(|(app, o)| DeploymentOffer {
                app: app.clone(),
                package: o.package.clone(),
                version: o.version.clone(),
                added_by: o.added_by.clone(),
                added_at: crate::system::rfc3339(o.added_at),
            })
            .collect(),
        created_by: d.created_by.clone(),
        created_at: crate::system::rfc3339(d.created_at),
        transfer: d.transfer.as_ref().map(|t| TransferShown {
            to: t.to.clone(),
            offered_by: t.offered_by.clone(),
            offered_at: crate::system::rfc3339(t.offered_at),
            expires_at: crate::system::rfc3339(
                t.offered_at
                    .saturating_add(crate::system::TRANSFER_TTL_SECS),
            ),
        }),
        transferred: d.transferred.as_ref().map(|t| TransferredShown {
            from: t.from.clone(),
            at: crate::system::rfc3339(t.at),
        }),
        sign_up: d.sign_up.clone(),
        signed_up: Some(s.sign_up.deployments.get(&d.id).map_or(0, |n| n.total)),
        hub: d.hub.clone(),
    }
}

/// `GET /deployers`: the cluster's deployment rules, its owner and every grant.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DeployerList {
    deployments: crate::system::Deployments,
    deployers: crate::system::Deployers,
    owner: Option<Deployer>,
    items: Vec<DeployerGrantView>,
    next: Option<String>,
}

/// One grant of [`DeployerList`]: `until` RFC 3339, `untilSecs` Unix seconds.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeployerGrantView {
    key: String,
    deployer: Option<Deployer>,
    until: Option<String>,
    until_secs: Option<u64>,
    granted_at: String,
    granted_by: String,
}

/// A deployment as its managers read it (`#Deployment`): its offers, who added each and when.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeploymentView {
    id: String,
    host: Option<String>,
    name: String,
    owner: Deployer,
    apps: Vec<DeploymentOffer>,
    created_by: String,
    created_at: String,
    transfer: Option<TransferShown>,
    transferred: Option<TransferredShown>,
    /// Who may sign up through it, how many a minute and in all; left out until its managers set it
    /// (then, under the `deployments` policy, it takes none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sign_up: Option<crate::system::DeploymentSignUp>,
    /// The accounts made through it so far without an invite, which its total counts. Always
    /// written; optional only for what a node from before writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signed_up: Option<u64>,
    /// Its hub, the instance whose one-way sends reach its customers' instances.
    hub: Option<String>,
}

/// The offer of a [`DeploymentView`] to another owner, waiting for acceptance.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TransferShown {
    to: Deployer,
    offered_by: String,
    offered_at: String,
    expires_at: String,
}

/// Whom a [`DeploymentView`] came from at its last hand-over.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct TransferredShown {
    from: Deployer,
    at: String,
}

/// One offer of a [`DeploymentView`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeploymentOffer {
    app: String,
    package: String,
    version: String,
    added_by: String,
    added_at: String,
}

/// `GET /deployments`.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DeploymentList {
    items: Vec<DeploymentView>,
    next: Option<String>,
    offered: Vec<OfferedDeployment>,
}

/// A deployment offered to an owner the caller acts for, as [`DeploymentList`] lists it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OfferedDeployment {
    id: String,
    name: String,
    owner: String,
    owner_name: Option<String>,
    apps: Vec<PublicDeploymentApp>,
    to: Deployer,
    offered_at: String,
    expires_at: String,
}

/// `POST /deployments`: the record the log made, and its frontend host.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DeploymentCreated {
    #[serde(flatten)]
    made: crate::system::DeploymentMade,
    host: Option<String>,
}

/// `GET /deployments/{id}`, public: its name, whose it is, and what it offers.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PublicDeployment {
    id: String,
    host: Option<String>,
    name: String,
    owner: DeploymentOwner,
    apps: Vec<PublicDeploymentApp>,
    /// Who may sign up through it, so a frontend on its host shows whether it takes new
    /// accounts before a passkey ceremony ([`public_sign_up`]); left out when the cluster's
    /// policy alone judges sign-ups through it.
    #[serde(rename = "signUp", default, skip_serializing_if = "Option::is_none")]
    sign_up: Option<crate::system::DeploymentSignUpPolicy>,
}

/// The owner of a [`PublicDeployment`]: its kind and name.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DeploymentOwner {
    kind: String,
    name: Option<String>,
}

/// `GET /ops/deployments/{id}`: a deployment and its owner's id.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OpsDeployment {
    id: String,
    owner: DeploymentOwnerId,
}

/// The owner of an [`OpsDeployment`]: its kind and id.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DeploymentOwnerId {
    kind: String,
    id: String,
}

/// One offer of a [`PublicDeployment`].
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PublicDeploymentApp {
    app: String,
    package: String,
    version: String,
}

/// `GET /deployments/{id}/secrets`: each name its offers declare or it holds a value for.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DeploymentSecrets {
    deployment: String,
    secrets: BTreeMap<String, DeploymentSecretView>,
}

/// One secret of [`DeploymentSecrets`]: never its value.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeploymentSecretView {
    apps: Vec<String>,
    declared_by: Vec<SecretDeclarer>,
    set: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    set_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    set_at: Option<u64>,
}

/// A release that declares a secret.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SecretDeclarer {
    package: String,
    version: String,
}

/// `GET /deployments/{id}/orgs`: the customer organizations, by counts only.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeploymentOrgs {
    deployment: String,
    items: Vec<DeploymentCustomer>,
    next: Option<String>,
    outside_orgs: u64,
}

/// One customer organization of [`DeploymentOrgs`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeploymentCustomer {
    org_id: String,
    name: Option<String>,
    member_count: u64,
    #[serde(rename = "activeMembers30d")]
    active_members_30d: u64,
    instances: u64,
    apps: Vec<CustomerApp>,
    first_created_at: String,
}

/// An app a customer runs, and its version.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct CustomerApp {
    app: String,
    version: String,
}

/// Create a deployment of `owner` (the caller's own account, or an
/// organization where it holds `MANAGE_PACKAGE` org-wide), with a passkey
/// assertion over `cluster / __create_deployment / { name, owner }` (a `412`
/// asks for it). Its id comes from that consent ([`deployment_id`]).
async fn deployment_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<DeploymentBody>,
) -> ApiResult<Json<DeploymentCreated>> {
    deployment_name_fits(&body.name).map_err(malformed)?;
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let standings = node
        .deployment_standings(&[&account], None, &[&body.owner])
        .await;
    let judged = crate::system::SystemState::judged_orgs(standings.clone());
    if !node.sys(|s| s.acts_for_with(&body.owner, &account, &judged)) {
        return Err(ApiError::forbidden(
            "a deployment is created by its owner account, or by MANAGE_PACKAGE in its organization",
        ));
    }
    node.refuse_undeployable(&account).await?;
    // An organization's deployment needs its recovery key: refused first, as apply would.
    if !node.sys(|s| s.keeps_recoverable(&body.owner)) {
        return Err(crate::node::rejected(crate::system::RECOVERY_KEY_REQUIRED));
    }
    let consent = consent(
        &node,
        &p,
        "cluster",
        "__create_deployment",
        &json!({ "name": body.name, "owner": body.owner }),
        body.confirm,
    )
    .await?;
    // Never `deployment_id("")`, which every consent without a nonce would share.
    let nonce = consent["nonce"]
        .as_str()
        .ok_or_else(|| ApiError::internal("the consent names no nonce"))?;
    let id = deployment_id(nonce);
    let host = node.deployment_host(&id);
    let out = node
        .sys_write(&SystemCmd::CreateDeployment {
            id,
            name: body.name,
            owner: body.owner,
            actor: account,
            at: command_time(&node),
            consent,
            standings,
        })
        .await?;
    // Its frontend host, `app_host::deployment_label`, for the resolver.
    let made = serde_json::from_value(out).map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(DeploymentCreated { made, host }))
}

/// Offer an installed release the manager sees as `app` (adding it, or
/// moving it to another release of its package), with a passkey assertion
/// over `deployment:{id} / __offer_app / { app, package, version }`.
async fn deployment_offer(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<OfferBody>,
) -> ApiResult {
    deployment_segment_fits(&body.app).map_err(malformed)?;
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let _d = managed_deployment(&node, &p, &id).await?;
    node.refuse_undeployable(&account).await?;
    let seen = node.release_used_fresh(&body.package, &body.version, &account);
    if !seen {
        return Err(ApiError::not_found(
            "no such release; install it before offering it",
        ));
    }
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__offer_app",
        &json!({ "app": body.app, "package": body.package, "version": body.version }),
        body.confirm,
    )
    .await?;
    let serving = node.release_org_view(&body.package).into_values().collect();
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::OfferApp {
            deployment: id,
            app: body.app,
            package: body.package,
            version: body.version,
            actor: account,
            at: command_time(&node),
            consent,
            serving,
            standings,
        })
        .await?,
    ))
}

/// Withdraw `app` from the deployment, with a passkey assertion over
/// `deployment:{id} / __withdraw_app / { app }`; refused while an instance
/// created from the deployment runs it.
async fn deployment_withdraw(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((id, app)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let d = managed_deployment(&node, &p, &id).await?;
    if !d.apps.contains_key(&app) {
        return Err(ApiError::not_found("the deployment offers no such app"));
    }
    let confirm = body.and_then(|Json(b)| b.confirm);
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__withdraw_app",
        &json!({ "app": app }),
        confirm,
    )
    .await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::WithdrawApp {
            deployment: id,
            app,
            actor: account,
            consent,
            standings,
        })
        .await?,
    ))
}

/// Delete a deployment that offers nothing, with a passkey assertion over
/// `deployment:{id} / __delete_deployment / {}`.
async fn deployment_delete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let _d = managed_deployment(&node, &p, &id).await?;
    let confirm = body.and_then(|Json(b)| b.confirm);
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__delete_deployment",
        &json!({}),
        confirm,
    )
    .await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::DeleteDeployment {
            deployment: id,
            actor: account,
            consent,
            standings,
        })
        .await?,
    ))
}

/// Offer a deployment the caller may hand over (its owner account, or an owner or admin of
/// its organization) to another owner, with a passkey assertion over
/// `deployment:{id} / __offer_deployment / { to }`; one offer waits at a time.
async fn deployment_transfer_offer(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DeploymentTransferBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let d = managed_deployment(&node, &p, &id).await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    let judged = crate::system::SystemState::judged_orgs(standings.clone());
    if !node.sys(|s| s.hands_over_with(&d.owner, &account, &judged)) {
        return Err(crate::node::rejected(crate::system::NOT_HANDING_OVER));
    }
    if !node.sys(|s| s.exists(&body.to)) {
        return Err(ApiError::not_found("no such account or organization"));
    }
    if body.to == d.owner {
        return Err(ApiError::bad_request(
            "SAME_OWNER",
            "the deployment is that owner's already",
        ));
    }
    let at = command_time(&node);
    if d.transfer.as_ref().is_some_and(|t| t.live(at)) {
        return Err(crate::node::rejected(crate::system::TRANSFER_PENDING));
    }
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__offer_deployment",
        &json!({ "to": body.to }),
        body.confirm,
    )
    .await?;
    Ok(Json(
        node.sys_write(&SystemCmd::OfferDeployment {
            deployment: id,
            to: body.to,
            actor: account,
            at,
            consent,
            standings,
        })
        .await?,
    ))
}

/// Accept a deployment offered to `to`, an owner the caller acts for, with a passkey
/// assertion over `deployment:{id} / __accept_deployment / { to }`: `to` becomes its owner.
/// Judged first as apply judges it, so no passkey is asked for what would be refused.
async fn deployment_transfer_accept(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DeploymentTransferBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let at = command_time(&node);
    let standings = node
        .deployment_standings(&[&account], Some(&id), &[&body.to])
        .await;
    let judged = crate::system::SystemState::judged_orgs(standings.clone());
    let offered_at = node.sys(|s| {
        let d = s
            .deployments
            .records.get(&id)
            .ok_or_else(|| ApiError::not_found("no such deployment"))?;
        if !s.acts_for_with(&body.to, &account, &judged) {
            return Err(ApiError::forbidden(
                "a deployment is accepted by the account it is offered to, or by MANAGE_PACKAGE in that organization",
            ));
        }
        let t = d
            .transfer
            .as_ref()
            .filter(|t| t.to == body.to)
            .ok_or_else(|| crate::node::rejected(crate::system::NO_TRANSFER))?;
        if !s.hands_over_with(&d.owner, &t.offered_by, &judged) {
            return Err(crate::node::rejected(crate::system::TRANSFER_STALE));
        }
        if !t.live(at) {
            return Err(crate::node::rejected(crate::system::TRANSFER_LAPSED));
        }
        if !s.granted(&body.to, at) {
            return Err(crate::node::not_a_deployer());
        }
        if !s.keeps_recoverable(&body.to) {
            return Err(crate::node::rejected(crate::system::RECOVERY_KEY_REQUIRED));
        }
        if s.deployments.records.values().filter(|d| d.owner == body.to).count()
            >= crate::system::MAX_DEPLOYMENTS_PER_OWNER
        {
            return Err(crate::node::rejected("quota exceeded: deployments per owner"));
        }
        Ok(t.offered_at)
    })?;
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__accept_deployment",
        &json!({ "to": body.to, "offeredAt": offered_at }),
        body.confirm,
    )
    .await?;
    Ok(Json(
        node.sys_write(&SystemCmd::AcceptDeployment {
            deployment: id,
            to: body.to,
            offered_at,
            actor: account,
            at,
            consent,
            standings,
        })
        .await?,
    ))
}

/// Drop the offer of a deployment, as a manager of its owner or of the owner it is
/// offered to, with a passkey assertion over
/// `deployment:{id} / __cancel_deployment_transfer / {}`.
async fn deployment_transfer_cancel(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    let judged = crate::system::SystemState::judged_orgs(standings.clone());
    node.sys(|s| {
        let d = s
            .deployments
            .records.get(&id)
            .ok_or_else(|| ApiError::not_found("no such deployment"))?;
        let receiver = d
            .transfer
            .as_ref()
            .is_some_and(|t| s.acts_for_with(&t.to, &account, &judged));
        if !s.acts_for_with(&d.owner, &account, &judged) && !receiver {
            return Err(ApiError::forbidden(
                "an offer of a deployment is cancelled by a manager of its owner or of the owner it is offered to",
            ));
        }
        if d.transfer.is_none() {
            return Err(crate::node::rejected(crate::system::NO_TRANSFER));
        }
        Ok(())
    })?;
    let confirm = body.and_then(|Json(b)| b.confirm);
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__cancel_deployment_transfer",
        &json!({}),
        confirm,
    )
    .await?;
    Ok(Json(
        node.sys_write(&SystemCmd::CancelDeploymentTransfer {
            deployment: id,
            actor: account,
            consent,
            standings,
        })
        .await?,
    ))
}

/// Name a deployment's hub, or clear it with `null`: a manager, with a passkey assertion over
/// `deployment:{id} / __set_hub / { hub }`. The hub is an instance of the deployment its owner
/// holds, in the owner's organization; its one-way sends then reach the deployment's
/// customers' instances in other organizations
/// ([Deployment hubs](https://calimero-network.github.io/core/protocol/xcall/#deployment-hubs)).
async fn deployment_hub(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DeploymentHubBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let d = managed_deployment(&node, &p, &id).await?;
    node.require_features(&[crate::system::cluster_version::Feature::DeploymentHub])
        .await?;
    // Refused before the step-up, as apply would.
    if let Some(hub) = &body.hub {
        if !node.sys(|s| s.holds_hub(&d, hub)) {
            return Err(ApiError::bad_request(
                "NOT_A_HUB",
                crate::system::HUB_NOT_HELD,
            ));
        }
    }
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__set_hub",
        &json!({ "hub": body.hub }),
        body.confirm,
    )
    .await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::SetDeploymentHub {
            deployment: id,
            hub: body.hub,
            actor: account,
            consent,
            standings,
        })
        .await?,
    ))
}

/// The deployments the caller manages: its own account's, and those of the
/// organizations where it holds `MANAGE_PACKAGE` org-wide; and, in `offered`, those
/// offered to an owner it acts for, waiting for its acceptance.
async fn deployment_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<DeploymentList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = signed_in(&node, &headers).await?;
    p.unbound()?;
    let account = p.account()?;
    let _caught_up = node.sys_fresh_from(p.sys_index).await;
    let now = command_time(&node);
    // Every owner a deployment names, every owner one is offered to, and who offered it:
    // an organization's standing is read for the accounts named only, and an offer is
    // listed once its offerer is judged a manager of the owner (`hands_over_with`).
    let (owners, offerers) = node.sys(|s| {
        let mut owners: Vec<Deployer> = Vec::new();
        let mut offerers = std::collections::BTreeSet::new();
        for d in s.deployments.records.values() {
            owners.push(d.owner.clone());
            if let Some(t) = &d.transfer {
                owners.push(t.to.clone());
                offerers.insert(t.offered_by.clone());
            }
        }
        (owners, offerers)
    });
    let accounts: Vec<&str> = std::iter::once(account.as_str())
        .chain(offerers.iter().map(String::as_str))
        .collect();
    let judged = crate::system::SystemState::judged_orgs(
        node.deployment_standings(&accounts, None, &owners.iter().collect::<Vec<_>>())
            .await,
    );
    let (deployments, offered) = node.sys(|s| {
        let managed = s
            .deployments
            .records
            .values()
            .filter(|d| s.acts_for_with(&d.owner, &account, &judged))
            .map(|d| deployment_json(&node, s, d))
            .collect::<Vec<DeploymentView>>();
        let offered = s
            .deployments
            .records
            .values()
            .filter_map(|d| {
                let t = d.transfer.as_ref()?;
                (t.live(now)
                    && s.acts_for_with(&t.to, &account, &judged)
                    && s.hands_over_with(&d.owner, &t.offered_by, &judged))
                .then(|| offered_json(s, d, t))
            })
            .collect();
        (managed, offered)
    });
    let (items, next) = report::page_of(
        deployments,
        after.as_deref(),
        limit,
        |d: &DeploymentView| d.id.clone(),
    );
    Ok(Json(DeploymentList {
        items,
        next,
        offered,
    }))
}

/// A deployment as anyone may read it, by id: its name, its owner's kind
/// and name, and the apps it offers with their releases; for frontends and
/// the customer's consent. Never its managers, members or customers.
/// Read on fresh state: a replica behind would still serve a deployment
/// deleted, or an app withdrawn, elsewhere.
async fn deployment_get(
    State(node): State<Arc<Node>>,
    Path(id): Path<String>,
) -> ApiResult<Json<PublicDeployment>> {
    let _caught_up = node.sys_fresh().await;
    node.sys(|s| {
        let d = s.deployments.records.get(&id)?;
        let (kind, name) = s.deployer_named(&d.owner);
        Some(PublicDeployment {
            id: d.id.clone(),
            host: node.deployment_host(&d.id),
            name: d.name.clone(),
            owner: DeploymentOwner {
                kind: kind.to_owned(),
                name,
            },
            apps: d
                .apps
                .iter()
                .map(|(app, o)| PublicDeploymentApp {
                    app: app.clone(),
                    package: o.package.clone(),
                    version: o.version.clone(),
                })
                .collect(),
            sign_up: public_sign_up(s, d),
        })
    })
    .map(Json)
    .ok_or_else(|| ApiError::not_found("no such deployment"))
}

/// Who may sign up through `d` as its public answer shows it: its own setting's policy; with
/// none, `none` under the `deployments` policy (a deployment opts in), else nothing, as the
/// cluster's policy alone judges sign-ups through it.
fn public_sign_up(
    s: &crate::system::SystemState,
    d: &Deployment,
) -> Option<crate::system::DeploymentSignUpPolicy> {
    match (&d.sign_up, s.governance().sign_up) {
        (Some(setting), _) => Some(setting.policy),
        (None, crate::system::SignUp::Deployments) => {
            Some(crate::system::DeploymentSignUpPolicy::None)
        }
        (None, _) => None,
    }
}

/// Whose deployment `id` is, by the owner's id: the operator confirms whom a
/// deployment's instances bill ([`crate::usage::developer`]) before granting it a secret.
async fn ops_deployment(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<OpsDeployment>> {
    operator(&node, &headers)?;
    let _caught_up = node.sys_fresh().await;
    node.sys(|s| {
        let d = s.deployments.records.get(&id)?;
        let (kind, owner) = match &d.owner {
            Deployer::Org(o) => ("org", o),
            Deployer::Account(a) => ("account", a),
        };
        Some(OpsDeployment {
            id: d.id.clone(),
            owner: DeploymentOwnerId {
                kind: kind.to_owned(),
                id: owner.clone(),
            },
        })
    })
    .map(Json)
    .ok_or_else(|| ApiError::not_found("no such deployment"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeploymentSecretBody {
    value: String,
    /// The manager's passkey, once the node asked for it (`412`).
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// A deployment's secrets as its managers read them: every name a release it
/// offers declares, or a release one of those references (`uses`), and every
/// name it holds a value of, each with the apps whose release declares it or
/// references one that does (none: the value is kept, unused, until cleared),
/// the releases that declare it (`declaredBy`), and, when it holds a value,
/// its fingerprint, who set it and when. Never a value.
fn deployment_secrets_json(s: &crate::system::SystemState, d: &Deployment) -> DeploymentSecrets {
    let held = s.deployments.deployment_secrets.get(&d.id);
    let mut rows: BTreeMap<String, DeploymentSecretView> = s
        .deployment_declarers(d)
        .into_iter()
        .map(|(name, by)| {
            let declared_by = by
                .declared_by
                .into_iter()
                .map(|(package, version)| SecretDeclarer { package, version })
                .collect();
            let row = DeploymentSecretView {
                apps: by.apps.into_iter().collect(),
                declared_by,
                ..DeploymentSecretView::default()
            };
            (name, row)
        })
        .collect();
    for (name, secret) in held.into_iter().flatten() {
        let row = rows.entry(name.clone()).or_default();
        row.set = true;
        row.fingerprint = Some(secret.fingerprint.clone());
        row.set_by = Some(secret.set_by.clone());
        row.set_at = Some(secret.set_at);
    }
    DeploymentSecrets {
        deployment: d.id.clone(),
        secrets: rows,
    }
}

/// The deployment's secrets, for its managers ([`deployment_secrets_json`]),
/// on fresh state: fingerprints, never values.
async fn deployment_secrets(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<DeploymentSecrets>> {
    let p = signed_in(&node, &headers).await?;
    p.unbound()?;
    let d = managed_deployment(&node, &p, &id).await?;
    Ok(Json(node.sys(|s| deployment_secrets_json(s, &d))))
}

/// Set the deployment's value of a secret a release it offers declares, or a
/// release one of those references (`uses`, for the apps it creates): every instance created from it uses
/// the value unless it set its own, only toward that secret's declared hosts,
/// and only where the instance's own release declares it. With a passkey
/// assertion over `deployment:{id} / __set_secret / { name, fingerprint }`
/// (never the value).
async fn deployment_secret_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((id, name)): Path<(String, String)>,
    Json(body): Json<DeploymentSecretBody>,
) -> ApiResult {
    let value = crate::component::SecretValue(body.value);
    check_secret(&name, &value)?;
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let d = managed_deployment(&node, &p, &id).await?;
    // Judged as apply judges it: the offered releases, and the releases they reference.
    if !node.sys(|s| s.deployment_declares(&d, &name) || s.deployment_uses_declare(&d, &name)) {
        return Err(crate::node::undeclared_secret());
    }
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__set_secret",
        &json!({ "name": name, "fingerprint": value.fingerprint() }),
        body.confirm,
    )
    .await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::SetDeploymentSecret {
            deployment: id,
            name,
            value,
            actor: account,
            at: command_time(&node),
            consent,
            standings,
        })
        .await?,
    ))
}

/// Remove the deployment's value of a secret, with a passkey assertion over
/// `deployment:{id} / __clear_secret / { name }`: its instances that set none
/// of their own fall back to the operator's.
async fn deployment_secret_clear(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((id, name)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let _d = managed_deployment(&node, &p, &id).await?;
    let held = node.sys(|s| {
        s.deployments
            .deployment_secrets
            .get(&id)
            .is_some_and(|h| h.contains_key(&name))
    });
    if !held {
        return Err(crate::node::rejected(crate::system::NO_DEPLOYMENT_SECRET));
    }
    let confirm = body.and_then(|Json(b)| b.confirm);
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__clear_secret",
        &json!({ "name": name }),
        confirm,
    )
    .await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::ClearDeploymentSecret {
            deployment: id,
            name,
            actor: account,
            consent,
            standings,
        })
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeploymentGateBody {
    /// The gate to name; `null` drops the deployment's.
    gate: Option<crate::system::SignUpGate>,
    /// The manager's passkey, once the node asked for it (`412`).
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Name the deployment's sign-up gate, or drop it (`gate: null`), with a manager's passkey
/// assertion over `deployment:{id} / __set_gate / { gate }`: a sign-up through the deployment on
/// the node's sign-in page then goes to the gate first, and goes on only with its admission
/// ([`crate::account_page`]).
async fn deployment_gate_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DeploymentGateBody>,
) -> ApiResult {
    if let Some(gate) = &body.gate {
        gate.check().map_err(crate::node::rejected)?;
    }
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let _d = managed_deployment(&node, &p, &id).await?;
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__set_gate",
        &crate::system::gate_args(body.gate.as_ref()),
        body.confirm,
    )
    .await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::SetDeploymentGate {
            deployment: id,
            gate: body.gate,
            actor: account,
            at: command_time(&node),
            consent,
            standings,
        })
        .await?,
    ))
}

/// The request body of `PUT /deployments/{id}/sign-up`: the policy, and the allowance and
/// total, each its default when left out.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeploymentSignUpBody {
    policy: crate::system::DeploymentSignUpPolicy,
    #[serde(default)]
    per_minute: Option<u32>,
    #[serde(default)]
    total: Option<u64>,
    /// The manager's passkey, once the node asked for it (`412`).
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Set who may sign up through the deployment, how many a minute and in all, with a passkey
/// assertion over `deployment:{id} / __set_sign_up / { signUp }`: a manager of it.
async fn deployment_sign_up_setting_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DeploymentSignUpBody>,
) -> ApiResult {
    let defaults = crate::system::DeploymentSignUp::default();
    let sign_up = crate::system::DeploymentSignUp {
        policy: body.policy,
        per_minute: body.per_minute.unwrap_or(defaults.per_minute),
        total: body.total.unwrap_or(defaults.total),
    };
    crate::system::check_deployment_sign_up(&sign_up).map_err(crate::node::rejected)?;
    node.require_features(&[crate::system::cluster_version::Feature::DeploymentSignUp])
        .await?;
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let _d = managed_deployment(&node, &p, &id).await?;
    let consent = consent(
        &node,
        &p,
        &format!("deployment:{id}"),
        "__set_sign_up",
        &crate::system::deployment_sign_up_args(&sign_up),
        body.confirm,
    )
    .await?;
    let standings = node.deployment_standings(&[&account], Some(&id), &[]).await;
    Ok(Json(
        node.sys_write(&SystemCmd::SetDeploymentSignUp {
            deployment: id,
            sign_up,
            actor: account,
            consent,
            standings,
        })
        .await?,
    ))
}

/// One customer organization of a deployment, as its listing counts it.
struct Customer<'a> {
    instances: u64,
    /// (app name in the deployment, the release its instance runs)
    apps: std::collections::BTreeSet<(&'a str, &'a str)>,
    /// When its first instance from the deployment was created.
    first: u64,
}

/// The organizations with instances created from the deployment, for its
/// managers, on fresh state: each organization's id and name, how many
/// instances it has from here, which of the deployment's apps they are and
/// the releases they run, when its first was created, and how many members
/// it has and how many of them were active in the last 30 days. Never who
/// the members are, teams, instance names or app data. `outsideOrgs` stays in
/// the answer for its readers and is always 0: every instance is in an organization.
async fn deployment_orgs(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<DeploymentOrgs>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = signed_in(&node, &headers).await?;
    p.unbound()?;
    let d = managed_deployment(&node, &p, &id).await?;
    let now = now_secs();
    let used = session_use(&node, now);
    Ok(Json(node.sys(|s| {
        let mut orgs: BTreeMap<&str, Customer<'_>> = BTreeMap::new();
        for a in s
            .apps
            .records
            .values()
            .filter(|a| a.deployment.as_deref() == Some(id.as_str()))
        {
            let org = a.org.as_str();
            let entry = orgs.entry(org).or_insert(Customer {
                instances: 0,
                apps: std::collections::BTreeSet::new(),
                first: u64::MAX,
            });
            entry.instances += 1;
            entry.first = entry.first.min(a.created_at);
            // The release the record names: a release found by its WASM could be a private
            // sibling of the one the instance runs.
            for (app, o) in &d.apps {
                if let Some(r) = a.release.as_ref().filter(|r| r.package == o.package) {
                    let _new = entry.apps.insert((app.as_str(), r.version.as_str()));
                }
            }
        }
        let (page, next) =
            crate::report::page_of(orgs, after.as_deref(), limit, |(org, _)| (*org).to_owned());
        let items = page
            .into_iter()
            .map(|(org, c)| {
                // Counts only: how many people, and how many were active in
                // the last 30 days; never who.
                let members = s.orgs.records.get(org).map(|o| o.members.keys());
                let (count, active) = members.into_iter().flatten().fold((0, 0), |(n, a), m| {
                    let recent =
                        last_active(s, m, &used).is_some_and(|t| t + ACTIVE_WINDOW_SECS > now);
                    (n + 1, a + u64::from(recent))
                });
                DeploymentCustomer {
                    org_id: org.to_owned(),
                    name: s.orgs.records.get(org).map(|o| o.name.clone()),
                    member_count: count,
                    active_members_30d: active,
                    instances: c.instances,
                    apps: c
                        .apps
                        .iter()
                        .map(|(app, version)| CustomerApp {
                            app: (*app).to_owned(),
                            version: (*version).to_owned(),
                        })
                        .collect(),
                    first_created_at: crate::system::rfc3339(c.first),
                }
            })
            .collect();
        DeploymentOrgs {
            deployment: id.clone(),
            items,
            next,
            outside_orgs: 0,
        }
    })))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/ops/deployers", post(ops_deployer_grant))
        .route("/ops/deployers/{key}", delete(ops_deployer_revoke))
        // The same revoke for an HTTP client whose DELETE carries no body
        // (calimero-client-py's), which the operator's proof needs.
        .route("/ops/deployers/{key}/revoke", post(ops_deployer_revoke))
        .route("/ops/deployments/{id}", get(ops_deployment))
        .route("/ops/deployments/granted", post(ops_deployments_granted))
        .route("/ops/cluster-owner", post(ops_cluster_owner))
        .route("/deployers", post(deployer_grant).get(deployer_list))
        .route("/deployers/{key}", delete(deployer_revoke))
        .route("/deployments", post(deployment_create).get(deployment_list))
        .route("/deployments/{id}", get(deployment_get).delete(deployment_delete))
        .route("/deployments/{id}/apps", post(deployment_offer))
        .route("/deployments/{id}/apps/{app}", delete(deployment_withdraw))
        .route("/deployments/{id}/orgs", get(deployment_orgs))
        .route(
            "/deployments/{id}/transfer",
            post(deployment_transfer_offer).delete(deployment_transfer_cancel),
        )
        .route(
            "/deployments/{id}/transfer/accept",
            post(deployment_transfer_accept),
        )
        .route("/deployments/{id}/sign-up", put(deployment_sign_up_setting_set))
        .route("/deployments/{id}/hub", post(deployment_hub))
        .route("/deployments/{id}/secrets", get(deployment_secrets))
        .route(
            "/deployments/{id}/secrets/{name}",
            put(deployment_secret_set).delete(deployment_secret_clear),
        )
        .route("/deployments/{id}/gate", put(deployment_gate_set))
}

/// The typed answers write the bytes the `json!` they replaced wrote: each
/// test keeps the replaced expression and compares the serialized text, key order included.
#[cfg(test)]
mod answer_tests {
    use serde::Serialize;
    use serde_json::{json, Value};

    use super::*;

    fn same<T: Serialize>(typed: &T, before: &Value) {
        assert_eq!(
            serde_json::to_string(typed).expect("serializes"),
            serde_json::to_string(before).expect("serializes")
        );
    }

    fn deployment() -> Deployment {
        serde_json::from_value(json!({
            "id": "d1", "name": "acme", "owner": { "org": "o1" },
            "apps": { "kv": { "package": "p1", "version": "1.0.0", "addedBy": "alice", "addedAt": 5 } },
            "createdBy": "alice", "createdAt": 4
        }))
        .expect("a deployment")
    }

    #[test]
    fn deployers_answer_as_before() {
        for until in [Some(1_800_000_000_u64), None] {
            let typed = DeployerList {
                deployments: crate::system::Deployments::Granted,
                deployers: crate::system::Deployers::Owner,
                owner: None,
                items: vec![DeployerGrantView {
                    key: "account:alice".to_owned(),
                    deployer: Deployer::from_key("account:alice"),
                    until: until.map(crate::system::rfc3339),
                    until_secs: until,
                    granted_at: crate::system::rfc3339(7),
                    granted_by: "operator".to_owned(),
                }],
                next: None,
            };
            let grant = json!({
                "key": "account:alice",
                "deployer": Deployer::from_key("account:alice"),
                "until": until.map(crate::system::rfc3339),
                "untilSecs": until,
                "grantedAt": crate::system::rfc3339(7),
                "grantedBy": "operator",
            });
            let before = json!({
                "deployments": crate::system::Deployments::Granted,
                "deployers": crate::system::Deployers::Owner,
                "owner": Option::<Deployer>::None,
                "items": [grant],
                "next": null,
            });
            same(&typed, &before);
        }
    }

    #[test]
    fn deployments_answer_as_before() {
        let d = deployment();
        for host in [Some("d1.apps.example.com".to_owned()), None] {
            // `deployment_json`, with the host the node would name.
            let view = DeploymentView {
                id: d.id.clone(),
                host: host.clone(),
                name: d.name.clone(),
                owner: d.owner.clone(),
                apps: d
                    .apps
                    .iter()
                    .map(|(app, o)| DeploymentOffer {
                        app: app.clone(),
                        package: o.package.clone(),
                        version: o.version.clone(),
                        added_by: o.added_by.clone(),
                        added_at: crate::system::rfc3339(o.added_at),
                    })
                    .collect(),
                created_by: d.created_by.clone(),
                created_at: crate::system::rfc3339(d.created_at),
                transfer: Some(TransferShown {
                    to: Deployer::Account("bob".to_owned()),
                    offered_by: "alice".to_owned(),
                    offered_at: crate::system::rfc3339(5),
                    expires_at: crate::system::rfc3339(5 + crate::system::TRANSFER_TTL_SECS),
                }),
                transferred: Some(TransferredShown {
                    from: Deployer::Org("o1".to_owned()),
                    at: crate::system::rfc3339(3),
                }),
                sign_up: None,
                signed_up: Some(3),
                hub: Some("h1".to_owned()),
            };
            let before = json!({
                "id": d.id,
                "host": host,
                "name": d.name,
                "owner": d.owner,
                "apps": d.apps.iter().map(|(app, o)| json!({
                    "app": app,
                    "package": o.package,
                    "version": o.version,
                    "addedBy": o.added_by,
                    "addedAt": crate::system::rfc3339(o.added_at),
                })).collect::<Vec<_>>(),
                "createdBy": d.created_by,
                "createdAt": crate::system::rfc3339(d.created_at),
                "transfer": json!({
                    "to": Deployer::Account("bob".to_owned()),
                    "offeredBy": "alice",
                    "offeredAt": crate::system::rfc3339(5),
                    "expiresAt": crate::system::rfc3339(5 + crate::system::TRANSFER_TTL_SECS),
                }),
                "transferred": json!({
                    "from": Deployer::Org("o1".to_owned()),
                    "at": crate::system::rfc3339(3),
                }),
                // Added with sign-up through a deployment: a deployment from before has no
                // setting, so `signUp` is left out.
                "signedUp": 3,
                "hub": "h1",
            });
            same(&view, &before);
            let offered = OfferedDeployment {
                id: d.id.clone(),
                name: d.name.clone(),
                owner: "org".to_owned(),
                owner_name: None,
                apps: vec![PublicDeploymentApp {
                    app: "a".to_owned(),
                    package: "p".to_owned(),
                    version: "1.0.0".to_owned(),
                }],
                to: Deployer::Account("bob".to_owned()),
                offered_at: crate::system::rfc3339(5),
                expires_at: crate::system::rfc3339(5 + crate::system::TRANSFER_TTL_SECS),
            };
            let offered_before = json!({
                "id": d.id,
                "name": d.name,
                "owner": "org",
                "ownerName": Option::<String>::None,
                "apps": [json!({ "app": "a", "package": "p", "version": "1.0.0" })],
                "to": Deployer::Account("bob".to_owned()),
                "offeredAt": crate::system::rfc3339(5),
                "expiresAt": crate::system::rfc3339(5 + crate::system::TRANSFER_TTL_SECS),
            });
            same(
                &DeploymentList {
                    items: vec![view],
                    next: None,
                    offered: vec![offered],
                },
                &json!({ "items": [before], "next": null, "offered": [offered_before] }),
            );
            let public = PublicDeployment {
                id: d.id.clone(),
                host: host.clone(),
                name: d.name.clone(),
                owner: DeploymentOwner {
                    kind: "org".to_owned(),
                    name: None,
                },
                apps: d
                    .apps
                    .iter()
                    .map(|(app, o)| PublicDeploymentApp {
                        app: app.clone(),
                        package: o.package.clone(),
                        version: o.version.clone(),
                    })
                    .collect(),
                sign_up: None,
            };
            let name: Option<String> = None;
            same(
                &public,
                &json!({
                    "id": d.id,
                    "host": host,
                    "name": d.name,
                    "owner": { "kind": "org", "name": name },
                    "apps": d.apps.iter().map(|(app, o)| json!({
                        "app": app, "package": o.package, "version": o.version,
                    })).collect::<Vec<_>>(),
                }),
            );
            // `POST /deployments`: the log's answer, then the host.
            let mut out = json!(crate::system::DeploymentMade {
                id: d.id.clone(),
                deployment: d.clone(),
            });
            let mut before = json!({ "id": d.id, "deployment": d });
            assert_eq!(out, before);
            let made = serde_json::from_value(out.clone()).expect("reads back");
            out["host"] = json!(host);
            before["host"] = json!(host);
            same(
                &DeploymentCreated {
                    made,
                    host: host.clone(),
                },
                &before,
            );
        }
    }

    #[test]
    fn secrets_and_customers_answer_as_before() {
        // A declared name with no value, and one with a value.
        let mut rows = BTreeMap::new();
        let _new = rows.insert(
            "API_KEY".to_owned(),
            DeploymentSecretView {
                apps: vec!["kv".to_owned()],
                declared_by: vec![SecretDeclarer {
                    package: "p1".to_owned(),
                    version: "1.0.0".to_owned(),
                }],
                ..DeploymentSecretView::default()
            },
        );
        let _new = rows.insert(
            "TOKEN".to_owned(),
            DeploymentSecretView {
                set: true,
                fingerprint: Some("fp".to_owned()),
                set_by: Some("account:alice".to_owned()),
                set_at: Some(9),
                ..DeploymentSecretView::default()
            },
        );
        let mut before_rows: BTreeMap<String, Value> = BTreeMap::new();
        let declared: Vec<Value> = vec![json!({ "package": "p1", "version": "1.0.0" })];
        let _new = before_rows.insert(
            "API_KEY".to_owned(),
            json!({ "apps": ["kv"], "declaredBy": declared, "set": false }),
        );
        let mut held = json!({ "apps": [], "declaredBy": [], "set": false });
        held["set"] = json!(true);
        held["fingerprint"] = json!("fp");
        held["setBy"] = json!("account:alice");
        held["setAt"] = json!(9_u64);
        let _new = before_rows.insert("TOKEN".to_owned(), held);
        same(
            &DeploymentSecrets {
                deployment: "d1".to_owned(),
                secrets: rows,
            },
            &json!({ "deployment": "d1", "secrets": before_rows }),
        );
        let (count, active) = (3, 1_u64);
        let instances = 2_u64;
        same(
            &DeploymentOrgs {
                deployment: "d1".to_owned(),
                items: vec![DeploymentCustomer {
                    org_id: "o2".to_owned(),
                    name: Some("Customer".to_owned()),
                    member_count: count,
                    active_members_30d: active,
                    instances,
                    apps: vec![CustomerApp {
                        app: "kv".to_owned(),
                        version: "1.0.0".to_owned(),
                    }],
                    first_created_at: crate::system::rfc3339(4),
                }],
                next: None,
                outside_orgs: 1,
            },
            &json!({ "deployment": "d1", "items": [json!({
                "orgId": "o2",
                "name": Some("Customer"),
                "memberCount": count,
                "activeMembers30d": active,
                "instances": instances,
                "apps": [json!({ "app": "kv", "version": "1.0.0" })],
                "firstCreatedAt": crate::system::rfc3339(4),
            })], "next": null, "outsideOrgs": 1_u64 }),
        );
    }
}
