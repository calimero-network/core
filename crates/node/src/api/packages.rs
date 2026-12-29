//! The API's routes for bundles, package releases and publishers.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;

const MAX_SERVICE_QUERY_BYTES: usize = 128; // a service name in `?service=`

/// The largest raw development bundle `POST /bundles` takes
/// ([Limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)).
const MAX_RAW_BUNDLE_BYTES: usize = 16 * 1024 * 1024;

async fn bundle_put(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<BundleStored>> {
    let account = installer(&node, &headers).await?.account()?;
    node.refuse_undeployable(&account).await?;
    if !node.config.allow_unsigned_bundles {
        return Err(ApiError::forbidden(
            "this node takes signed packages only (POST /packages); raw WASM is for development",
        ));
    }
    if body.len() > MAX_RAW_BUNDLE_BYTES {
        return Err(ApiError::new(
            413,
            "TOO_LARGE",
            "bundles are limited to 16 MiB",
        ));
    }
    let hash = hex::encode(sha256(&body));
    // Refuse what no app could run before replicating it: a core module (an SDK
    // 0.12 app) is `400 UNSUPPORTED_BUNDLE`; a component must pass the engine's
    // prepare, else `400 BAD_BUNDLE`.
    if crate::types::executor_of(&body) != crate::types::Executor::Component {
        return Err(ApiError::unsupported_bundle());
    }
    let _prepared = node
        .compile(crate::compile::Engine::App, &account, &hash, body.to_vec())
        .await?;
    node.replicate_bundle(&hash, &body).await?;
    let _ok = node
        .sys_write(&SystemCmd::PutBundle {
            hash: hash.clone(),
            size: body.len() as u64,
            actor: account,
            at: command_time(&node),
        })
        .await?;
    Ok(Json(BundleStored { hash }))
}

/// Install an uploaded, signed `.mpk`.
async fn package_upload(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> ApiResult<Json<crate::packages::PackageInstalled>> {
    let account = installer(&node, &headers).await?.account()?;
    uploads_allowed(&node)?;
    Ok(Json(
        node.install_upload(Arc::from(body.to_vec()), &account, q.org.as_deref())
            .await?,
    ))
}

/// Uploads are for development: a production cluster installs every release
/// from its registry, which any node can fetch it from again.
fn uploads_allowed(node: &Node) -> Result<(), ApiError> {
    if node.config.allow_package_uploads {
        return Ok(());
    }
    Err(ApiError::new(
        403,
        "UPLOADS_DISABLED",
        "this node installs packages from its registry only (POST /packages/install); uploads are for development (--dev)",
    ))
}

#[derive(Deserialize)]
pub(super) struct InstallBody {
    package: String,
    version: String,
}

/// `POST /packages/install`: an account names the organization it installs for.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountInstallBody {
    package: String,
    version: String,
    #[serde(default)]
    org: Option<String>,
}

/// `POST /packages?org=`: the organization an upload is private to.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UploadQuery {
    #[serde(default)]
    org: Option<String>,
}

/// Install `package@version` from the registry: verified here, then fetched
/// and verified again by every node that runs it.
async fn package_install(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<AccountInstallBody>,
) -> ApiResult<Json<crate::packages::PackageInstalled>> {
    let account = installer(&node, &headers).await?.account()?;
    Ok(Json(
        node.install_from_registry(&body.package, &body.version, &account, body.org.as_deref())
            .await?,
    ))
}

/// The releases of `p` that `who` (an account, or `system::OPERATOR`) may see, oldest first,
/// `None` when that is none, so a package they may not use is not listed and answers `404`
/// ([`SystemState::sees_release`]). `frontend`: `who` came through `p`'s own frontend
/// ([`SystemState::sees_release_from`]).
pub(super) fn visible_releases<'a>(
    s: &'a SystemState,
    p: &crate::system::PackageRecord,
    who: &'a str,
    frontend: bool,
) -> Option<Vec<&'a crate::system::PackageVersion>> {
    let mut versions: Vec<_> = s.releases_used(&p.name, who, frontend).collect();
    versions.sort_by(|a, b| crate::system::compare_versions(&a.version, &b.version));
    (!versions.is_empty()).then_some(versions)
}

/// One release as `who` sees it.
fn release_view(
    s: &SystemState,
    v: &crate::system::PackageVersion,
    who: &str,
) -> PackageVersionView {
    PackageVersionView {
        visibility: v.visibility_shown(),
        orgs: if v.visibility_shown() == Some(crate::system::Visibility::Private) {
            s.release_orgs_of(v, who)
                .map(|o| ReleaseOrg {
                    org_id: o.org_id.clone(),
                    name: o.name.clone(),
                })
                .collect()
        } else {
            Vec::new()
        },
        version: v.version.clone(),
        mpk: v.mpk.clone(),
        size: v.mpk_size,
        source: v.source,
        services: v.services.clone(),
        components: v.components,
        metadata: v.metadata.clone(),
        outbound: v.outbound.clone(),
        installed_by: v.installed_by.clone(),
        installed_at: v.installed_at,
    }
}

/// `p` for `GET /packages`: its newest release the caller sees and how many they see.
pub(super) fn package_summary(
    s: &SystemState,
    p: &crate::system::PackageRecord,
    who: &str,
    frontend: bool,
) -> Option<PackageSummary> {
    let versions = visible_releases(s, p, who, frontend)?;
    let latest = versions.last()?;
    Some(PackageSummary {
        package: p.name.clone(),
        signer_id: p.signer_id.clone(),
        owner: p.owner.clone(),
        latest: latest.version.clone(),
        latest_release: release_view(s, latest, who),
        version_count: versions.len(),
    })
}

/// One page of `p`'s releases for `GET /packages/{package}`, oldest first by version.
pub(super) fn package_versions(
    s: &SystemState,
    p: &crate::system::PackageRecord,
    who: &str,
    frontend: bool,
    after: Option<&str>,
    limit: usize,
) -> Option<PackageVersions> {
    let versions = visible_releases(s, p, who, frontend)?;
    let latest = versions.last()?.version.clone();
    let mut page: Vec<_> = versions
        .into_iter()
        .filter(|v| {
            after.is_none_or(|a| {
                crate::system::compare_versions(&v.version, a) == std::cmp::Ordering::Greater
            })
        })
        .take(limit.saturating_add(1))
        .collect();
    let next = (page.len() > limit)
        .then(|| {
            page.truncate(limit);
            page.last().map(|v| report::cursor_of(&v.version))
        })
        .flatten();
    Some(PackageVersions {
        package: p.name.clone(),
        signer_id: p.signer_id.clone(),
        owner: p.owner.clone(),
        latest,
        items: page.into_iter().map(|v| release_view(s, v, who)).collect(),
        next,
    })
}

/// A package in `GET /packages` (`#PackageSummary`): its newest release the caller sees.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageSummary {
    package: String,
    signer_id: String,
    owner: String,
    latest: String,
    latest_release: PackageVersionView,
    version_count: usize,
}

/// A package as `GET /packages/{package}` answers it (`#Package`): a page of the releases the
/// caller sees, oldest first.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageVersions {
    package: String,
    signer_id: String,
    owner: String,
    latest: String,
    items: Vec<PackageVersionView>,
    next: Option<String>,
}

/// One release of a package.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageVersionView {
    version: String,
    mpk: String,
    size: u64,
    source: crate::system::BundleSource,
    services: BTreeMap<String, String>,
    components: crate::types::Components,
    metadata: Value,
    outbound: Vec<String>,
    installed_by: String,
    installed_at: u64,
    /// Left out for a release recorded before the node kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visibility: Option<crate::system::Visibility>,
    /// Of a private release's organizations, only those the caller is a member of.
    #[serde(default)]
    orgs: Vec<ReleaseOrg>,
}

/// An organization a private [`PackageVersionView`] is for.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReleaseOrg {
    org_id: String,
    name: String,
}

/// The packages the caller may see (`package_summary`): on a cluster several
/// organizations share, one organization's releases are not another's to list.
async fn package_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<PackageList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let principal = signed_in(&node, &headers).await?;
    let account = principal.account()?;
    node.sys_fresh_from(principal.sys_index).await;
    let packages: Vec<PackageSummary> = node.sys(|s| {
        s.packages
            .records
            .values()
            .filter_map(|p| {
                package_summary(
                    s,
                    p,
                    &account,
                    principal.bound_app() == Some(p.name.as_str()),
                )
            })
            .collect()
    });
    let (items, next) = report::page_of(packages, after.as_deref(), limit, |p| p.package.clone());
    Ok(Json(PackageList { items, next }))
}

async fn package_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<PackageVersions>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let principal = signed_in(&node, &headers).await?;
    let account = principal.account()?;
    let frontend = principal.bound_app() == Some(package.as_str());
    node.sys_fresh_from(principal.sys_index).await;
    package_page(&node, &package, &account, frontend, after.as_deref(), limit)
}

/// One page of `package`'s releases `who` may see, `404` when none.
fn package_page(
    node: &Node,
    package: &str,
    who: &str,
    frontend: bool,
    after: Option<&str>,
    limit: usize,
) -> ApiResult<Json<PackageVersions>> {
    node.sys(|s| {
        package_versions(
            s,
            s.package_used(package, who, frontend)?,
            who,
            frontend,
            after,
            limit,
        )
    })
    .map(Json)
    .ok_or_else(|| ApiError::not_found("no such package"))
}

/// A release's recipes: name to source and hash, read from the signed package.
async fn package_recipes(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((package, version)): Path<(String, String)>,
) -> ApiResult {
    let principal = signed_in(&node, &headers).await?;
    let account = principal.account()?;
    let frontend = principal.bound_app() == Some(package.as_str());
    node.sys_fresh_from(principal.sys_index).await;
    let release = node
        .sys(|s| {
            s.releases_used(&package, &account, frontend)
                .find(|v| v.version == version)
                .cloned()
        })
        .ok_or_else(|| ApiError::not_found("no such package version"))?;
    Ok(Json(json!(node.release_recipes(&package, &release).await?)))
}

/// The longest package name `GET /packages/{package}/{version}/frontend` looks up; a longer
/// one is no package.
const MAX_FRONTEND_PACKAGE_BYTES: usize = 256;

/// `GET /packages/{package}/{version}/frontend`: what the release's frontend is, file by file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FrontendDigests {
    package: String,
    version: String,
    /// The entry's path, relative to the frontend root (`index.html`).
    entry: String,
    /// A page of the files the node serves for this release, by path (a cursor names a position, as
    /// a path may be longer than a cursor carries).
    items: Vec<FrontendFileDigest>,
    next: Option<String>,
}

/// One frontend file: its path relative to the frontend root (served at
/// `/{version}/{path}`), its SHA-256 (lowercase hex) and its size in bytes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FrontendFileDigest {
    path: String,
    sha256: String,
    size: u64,
}

/// A release's frontend files and their digests, for a client that checks the page it was
/// served against what this attested node verified at install (the publisher's signature over
/// every file): the browser extension of mero-tee's frontend verification. Public, as the files
/// themselves are (`app_host`): anyone may load a package's page, so anyone may check it.
async fn package_frontend(
    State(node): State<Arc<Node>>,
    Path((package, version)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<FrontendDigests>> {
    let (limit, after) = (q.limit()?, q.after()?);
    if package.len() > MAX_FRONTEND_PACKAGE_BYTES
        || version.len() > crate::system::MAX_RELEASE_VERSION_BYTES
    {
        return Err(ApiError::not_found("no such frontend"));
    }
    let frontend = node
        .frontend(&package, &version)
        .await?
        .ok_or_else(|| ApiError::not_found("no such frontend"))?;
    let files = frontend
        .digests()
        .map(|(path, sha256, size)| FrontendFileDigest {
            path: path.to_owned(),
            sha256: sha256.to_owned(),
            size,
        });
    let (items, next) = report::position_page(files, after.as_deref(), limit);
    Ok(Json(FrontendDigests {
        entry: frontend.entry().to_owned(),
        items,
        next,
        package,
        version,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CapabilitiesQuery {
    #[serde(default)]
    service: Option<String>,
}

/// A release's capability card, before any app of it exists.
async fn package_capabilities(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((package, version)): Path<(String, String)>,
    Query(q): Query<CapabilitiesQuery>,
) -> ApiResult<Json<CapabilityCard>> {
    let principal = signed_in(&node, &headers).await?;
    if q.service
        .as_ref()
        .is_some_and(|s| s.len() > MAX_SERVICE_QUERY_BYTES)
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("service is limited to {MAX_SERVICE_QUERY_BYTES} bytes"),
        ));
    }
    let account = principal.account()?;
    let frontend = principal.bound_app() == Some(package.as_str());
    node.sys_fresh_from(principal.sys_index).await;
    let release = node
        .sys(|s| {
            s.releases_used(&package, &account, frontend)
                .find(|v| v.version == version)
                .cloned()
        })
        .ok_or_else(|| ApiError::not_found("no such package version"))?;
    let card =
        crate::consent_page::release_capabilities(&node, &package, &release, q.service.as_deref())
            .await?;
    // Where an instance of it could send data: the release and every app its `uses`
    // would create with it (empty: no data leaves Calimero).
    let at = crate::system::PackageRef {
        package: package.clone(),
        version: version.clone(),
        service: card["service"].as_str().map(str::to_owned),
        compute: false,
    };
    // A member release that is not installed here (`409 USES_NOT_INSTALLED` at create)
    // leaves the unit unknown: `null`, never a card the release alone would mislead with.
    let described = crate::egress::release_unit(&node, &at, (&account, None))
        .await
        .ok()
        .map(|unit| {
            crate::egress::describe(&crate::egress::Placed {
                unit,
                apps: std::collections::BTreeMap::new(),
            })
        });
    let mut card: CapabilityCard =
        serde_json::from_value(card).map_err(|e| ApiError::internal(&e.to_string()))?;
    card.destinations = described.as_ref().map(|d| d.destinations.clone());
    card.members = described.map(|d| d.members);
    Ok(Json(card))
}

/// Refuses, as apply refuses a missing one, an uninstall of `version`, or with none of `package`,
/// where the account may use no such release. With none, apply takes every release root's mirror
/// shows the account: `503` while it may use only some of them.
async fn refuse_unusable(
    node: &Node,
    p: &Principal,
    package: &str,
    version: Option<&str>,
) -> Result<String, ApiError> {
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    // No command carries this standing, so the node judges it on the organizations as of now.
    let taken = version.map_or(Releases::Shown, Releases::Named);
    if node.package_used_now(package, taken, &account).await? {
        return Ok(account);
    }
    let other = (node.package_used_now(package, Releases::Any, &account)).await?;
    Err(match version {
        _ if !other => crate::node::rejected("no such package"),
        Some(_) => crate::node::rejected("no such version"),
        None => crate::node::behind(),
    })
}

async fn package_uninstall(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = refuse_unusable(&node, &p, &package, None).await?;
    Ok(Json(
        node.sys_write(&SystemCmd::UninstallPackage {
            package,
            version: None,
            actor: account,
        })
        .await?,
    ))
}

async fn package_version_uninstall(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((package, version)): Path<(String, String)>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = refuse_unusable(&node, &p, &package, Some(&version)).await?;
    Ok(Json(
        node.sys_write(&SystemCmd::UninstallPackage {
            package,
            version: Some(version),
            actor: account,
        })
        .await?,
    ))
}

/// The operator installs an uploaded, signed `.mpk` (where it upgrades apps,
/// it needs the releases it upgrades to). Checked as any install is.
async fn ops_package_upload(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<crate::packages::PackageInstalled>> {
    operator(&node, &headers)?;
    uploads_allowed(&node)?;
    Ok(Json(
        node.install_upload(Arc::from(body.to_vec()), crate::system::OPERATOR, None)
            .await?,
    ))
}

/// The operator installs `package@version` from the registry.
async fn ops_package_install(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<InstallBody>,
) -> ApiResult<Json<crate::packages::PackageInstalled>> {
    operator(&node, &headers)?;
    Ok(Json(
        node.install_from_registry(&body.package, &body.version, crate::system::OPERATOR, None)
            .await?,
    ))
}

/// The releases the operator installed: publisher metadata, no app data, and
/// nothing an account installed.
async fn ops_package_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<PackageList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    operator(&node, &headers)?;
    // An install committed through another node is listed (read index).
    node.sys_fresh().await;
    let packages: Vec<PackageSummary> = node.sys(|s| {
        s.packages
            .records
            .values()
            .filter_map(|p| package_summary(s, p, crate::system::OPERATOR, false))
            .collect()
    });
    let (items, next) = report::page_of(packages, after.as_deref(), limit, |p| p.package.clone());
    Ok(Json(PackageList { items, next }))
}

/// A page of one package's releases the operator installed, as [`package_get`] answers an
/// account: an older release the operator pins is listed with what it declares.
async fn ops_package_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<PackageVersions>> {
    let (limit, after) = (q.limit()?, q.after()?);
    operator(&node, &headers)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    package_page(
        &node,
        &package,
        crate::system::OPERATOR,
        false,
        after.as_deref(),
        limit,
    )
}

/// The operator uninstalls a package it installed.
async fn ops_package_uninstall(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
) -> ApiResult {
    operator(&node, &headers)?;
    Ok(Json(
        node.sys_write(&SystemCmd::UninstallPackage {
            package,
            version: None,
            actor: crate::system::OPERATOR.to_owned(),
        })
        .await?,
    ))
}

async fn ops_package_version_uninstall(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((package, version)): Path<(String, String)>,
) -> ApiResult {
    operator(&node, &headers)?;
    Ok(Json(
        node.sys_write(&SystemCmd::UninstallPackage {
            package,
            version: Some(version),
            actor: crate::system::OPERATOR.to_owned(),
        })
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PublisherBody {
    signer_id: String,
    public_key: String,
    signature: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Bind a package signing key to the organization: the key's Ed25519
/// signature over `system::publisher_binding_message` (this cluster's name,
/// the organization, the key, the key's binding generation from
/// `GET /publishers/{signer}`), by a member holding `APPROVE_RELEASES`, with a
/// passkey assertion. The organization then approves the node images every
/// instance of the key's packages runs on, and upgrades those whose package
/// says `upgrades: publisher`. Binding again moves the key, with a new
/// signature from it.
async fn org_publisher(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<PublisherBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let (member, holds, generation) = node.sys_with_org(&org, |s, o| {
        (
            o.is_some_and(|o| o.role(&account).is_some()),
            s.holds_approve_releases_at(o, &account),
            s.binding_generation(&body.signer_id),
        )
    });
    if !member {
        return Err(ApiError::not_found("no such organization"));
    }
    if !holds {
        return Err(ApiError::forbidden(
            "binding a publisher key needs APPROVE_RELEASES in the organization",
        ));
    }
    let cluster = node.config.cluster.clone();
    let proof = crate::system::PublisherProof {
        public_key: body.public_key,
        signature: body.signature,
    };

    let message =
        crate::system::publisher_binding_message(&cluster, &org, &body.signer_id, generation);
    if !proof.proves(&body.signer_id, &message) {
        return Err(ApiError::forbidden(
            "the proof is not that key's signature over this binding",
        ));
    }
    // Before the passkey step-up: a `503` here must not use the approval up.
    let standing = node.carried_standing(&org, &account, &[]).await?;
    let consent = consent(
        &node,
        &p,
        &format!("org:{org}"),
        "__bind_publisher",
        &json!({ "signerId": body.signer_id, "generation": generation }),
        body.confirm,
    )
    .await?;
    Ok(Json(
        node.sys_write(&SystemCmd::BindPublisher {
            signer_id: body.signer_id,
            org,
            cluster,
            proof,
            actor: account,
            consent,
            standing,
        })
        .await?,
    ))
}

/// `POST /packages/{package}/handover`: the package's current signing key hands it to `to`,
/// and `to` signs the same statement to take it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct HandoverBody {
    to: String,
    public_key: String,
    signature: String,
    to_public_key: String,
    to_signature: String,
}

/// `GET /packages/{package}/handover`, and what a handover answers: who signs the package now,
/// and the generation the next handover signs.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageHandover {
    package: String,
    cluster: String,
    signer_id: String,
    generation: u64,
}

fn handover_state(
    node: &Node,
    package: &str,
    account: &str,
    frontend: bool,
) -> Option<PackageHandover> {
    node.sys(|s| {
        let record = s.package_used(package, account, frontend)?;
        Some(PackageHandover {
            package: package.to_owned(),
            cluster: node.config.cluster.clone(),
            signer_id: record.signer_id.clone(),
            generation: record.generation(),
        })
    })
}

/// What the package's key signs to hand it over next: the cluster, who signs it now and the
/// generation, for anyone who sees the package.
async fn package_handover_state(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
) -> ApiResult<Json<PackageHandover>> {
    let p = signed_in(&node, &headers).await?;
    let account = p.account()?;
    node.sys_fresh_from(p.sys_index).await;
    handover_state(
        &node,
        &package,
        &account,
        p.bound_app() == Some(package.as_str()),
    )
    .map(Json)
    .ok_or_else(|| ApiError::not_found("no such package"))
}

/// Hand a package to a new signing key: the current key's Ed25519 signature over
/// `system::package_handover_message` (this cluster's name, the package, the key now and the
/// new one, the generation from `GET /packages/{package}/handover`), carried by anyone who
/// sees the package, or by an `APPROVE_RELEASES` holder of the organization that governs it.
/// Releases the new key signs are then accepted and the old key's are not; the package's pinned
/// instances follow.
async fn package_handover(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
    Json(body): Json<HandoverBody>,
) -> ApiResult<Json<PackageHandover>> {
    let p = installer(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh_from(p.sys_index).await)?;
    let state = handover_state(&node, &package, &account, false)
        .ok_or_else(|| ApiError::not_found("no such package"))?;
    let cluster = state.cluster.clone();
    let proof = crate::system::PublisherProof {
        public_key: body.public_key,
        signature: body.signature,
    };
    let to_proof = crate::system::PublisherProof {
        public_key: body.to_public_key,
        signature: body.to_signature,
    };
    let message = crate::system::package_handover_message(
        &cluster,
        &package,
        &state.signer_id,
        &body.to,
        state.generation,
    );
    if !proof.proves(&state.signer_id, &message) || !to_proof.proves(&body.to, &message) {
        return Err(ApiError::forbidden(
            "the proofs are not the current key's and the new key's signatures over this handover",
        ));
    }
    let governing = node.sys(|s| {
        let org = s.publisher_for_package(&package, &state.signer_id);
        org.cloned()
    });
    let standing = match governing {
        Some(org) => {
            // Judged here too: the command carries the standing once every node applies it.
            let now = node.standing(&org, &[&account]).await?;
            if !node.sys(|s| s.holds_approve_releases_at(now.as_deref(), &account)) {
                let refused = crate::system::HANDOVER_NEEDS_APPROVE_RELEASES;
                return Err(crate::node::rejected(refused));
            }
            now.filter(|_| {
                node.feature_logged(crate::system::cluster_version::Feature::CarriedStandings)
            })
        }
        None => None,
    };
    let _done = node
        .sys_write(&SystemCmd::HandOverPackage {
            package: package.clone(),
            from: state.signer_id,
            to: body.to,
            cluster,
            proof,
            to_proof,
            actor: account.clone(),
            standing,
        })
        .await?;
    node.sys_fresh().await;
    handover_state(&node, &package, &account, false)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("no such package"))
}

/// What a key signs to bind it here next: this cluster's name and the key's
/// binding generation, and whether it is bound now. For anyone signed in.
async fn publisher_binding(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(signer): Path<String>,
) -> ApiResult<Json<PublisherBinding>> {
    let _p = signed_in(&node, &headers).await?;
    node.sys_fresh().await;
    Ok(Json(node.sys(|s| PublisherBinding {
        generation: s.binding_generation(&signer),
        bound: s.publisher_of_signer(&signer).is_some(),
        signer_id: signer.clone(),
        cluster: node.config.cluster.clone(),
    })))
}

/// `GET /publishers/{signer}`: whether a package signing key is bound to an organization here
/// (never which), and its binding generation (`0`: never bound).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PublisherBinding {
    signer_id: String,
    cluster: String,
    generation: u64,
    bound: bool,
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/bundles", post(bundle_put))
        .route("/packages", post(package_upload).get(package_list))
        .route("/packages/install", post(package_install))
        .route(
            "/packages/{package}",
            get(package_get).delete(package_uninstall),
        )
        .route(
            "/packages/{package}/{version}",
            delete(package_version_uninstall),
        )
        .route(
            "/packages/{package}/{version}/recipes",
            get(package_recipes),
        )
        .route(
            "/packages/{package}/{version}/capabilities",
            get(package_capabilities),
        )
        .route(
            "/packages/{package}/{version}/frontend",
            get(package_frontend),
        )
        .route(
            "/packages/{package}/handover",
            get(package_handover_state).post(package_handover),
        )
        .route("/orgs/{org}/publishers", post(org_publisher))
        .route("/publishers/{signer}", get(publisher_binding))
        .route(
            "/ops/packages",
            post(ops_package_upload).get(ops_package_list),
        )
        .route("/ops/packages/install", post(ops_package_install))
        .route(
            "/ops/packages/{package}",
            get(ops_package_get).delete(ops_package_uninstall),
        )
        .route(
            "/ops/packages/{package}/{version}",
            delete(ops_package_version_uninstall),
        )
}

/// `POST /bundles`: the stored WASM's hash (development only).
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct BundleStored {
    hash: String,
}

/// The packages the caller may see.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PackageList {
    items: Vec<PackageSummary>,
    next: Option<String>,
}

/// `GET /packages/{package}/{version}/capabilities`: a release's capability card (the release,
/// its signer, outbound prefixes, the origins its page may connect to, the pages other websites
/// may frame, secrets, `uses` and ABI, as the consent page shows each side
/// of an upgrade), and where an instance of it could send data (`null`: a member release is
/// not installed here).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CapabilityCard {
    package: String,
    version: String,
    service: Option<String>,
    bundle: String,
    mpk: String,
    manifest_hash: String,
    signer: String,
    name: Option<String>,
    author: Option<String>,
    outbound: Vec<String>,
    /// Left out when the release's page connects nowhere else, as a node before it sends it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    connect: Vec<String>,
    /// The pages of its frontend other websites may frame (`frontend.embed`); left out when
    /// it marks none, as a node before it sends it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    embed: Vec<String>,
    secret_bindings: Vec<String>,
    secrets: Value,
    uses: Value,
    abi: Value,
    /// `true` when the manifest declares `bytes.egress`: its views may stream bytes to callers
    /// outside the owner and the organization's members, once the owner turns that on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    bytes_egress: bool,
    /// The views the release marks `public_view`, which anyone reads once egress is on; left out
    /// when it has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    public_views: Vec<String>,
    #[serde(default)]
    destinations: Option<Vec<String>>,
    #[serde(default)]
    members: Option<std::collections::BTreeMap<String, crate::egress::UnitMember>>,
}
