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
            at: now_secs(),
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

/// `p` as `who` (an account, or `system::OPERATOR`) may see it: only the
/// releases [`SystemState::sees_release`] lets them see, `None` when that is
/// none, so a package they may not use is not listed and answers `404`.
/// `frontend`: `who` came through `p`'s own frontend
/// ([`SystemState::sees_release_from`]).
pub(super) fn package_json(
    s: &SystemState,
    p: &crate::system::PackageRecord,
    who: &str,
    frontend: bool,
) -> Option<PackageAnswer> {
    let mut versions: Vec<&crate::system::PackageVersion> =
        s.releases_used(&p.name, who, frontend).collect();
    if versions.is_empty() {
        return None;
    }
    versions.sort_by(|a, b| crate::system::compare_versions(&a.version, &b.version));
    Some(PackageAnswer {
        package: p.name.clone(),
        signer_id: p.signer_id.clone(),
        owner: p.owner.clone(),
        latest: versions.last()?.version.clone(),
        versions: versions
            .iter()
            .map(|v| PackageVersionView {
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
            })
            .collect(),
    })
}

/// A package as the API answers it (`#Package`): the releases the caller sees, oldest first.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageAnswer {
    package: String,
    signer_id: String,
    owner: String,
    latest: String,
    versions: Vec<PackageVersionView>,
}

/// One release of a [`PackageAnswer`].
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

/// The packages the caller may see (`package_json`): on a cluster several
/// organizations share, one organization's releases are not another's to list.
async fn package_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<PackageList>> {
    let principal = signed_in(&node, &headers).await?;
    let account = principal.account()?;
    node.sys_fresh_from(principal.sys_index).await;
    let packages: Vec<PackageAnswer> = node.sys(|s| {
        s.packages
            .records
            .values()
            .filter_map(|p| {
                package_json(
                    s,
                    p,
                    &account,
                    principal.bound_app() == Some(p.name.as_str()),
                )
            })
            .collect()
    });
    Ok(Json(PackageList { packages }))
}

async fn package_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
) -> ApiResult<Json<PackageAnswer>> {
    let principal = signed_in(&node, &headers).await?;
    let account = principal.account()?;
    let frontend = principal.bound_app() == Some(package.as_str());
    node.sys_fresh_from(principal.sys_index).await;
    node.sys(|s| {
        package_json(
            s,
            s.package_used(&package, &account, frontend)?,
            &account,
            frontend,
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
    /// Every file the node serves for this release, by path.
    files: Vec<FrontendFileDigest>,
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
) -> ApiResult<Json<FrontendDigests>> {
    if package.len() > MAX_FRONTEND_PACKAGE_BYTES
        || version.len() > crate::system::MAX_RELEASE_VERSION_BYTES
    {
        return Err(ApiError::not_found("no such frontend"));
    }
    let frontend = node
        .frontend(&package, &version)
        .await?
        .ok_or_else(|| ApiError::not_found("no such frontend"))?;
    Ok(Json(FrontendDigests {
        entry: frontend.entry().to_owned(),
        files: frontend
            .digests()
            .map(|(path, sha256, size)| FrontendFileDigest {
                path: path.to_owned(),
                sha256: sha256.to_owned(),
                size,
            })
            .collect(),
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

/// Refuses, as apply refuses a missing one, an uninstall of releases `account` may not use:
/// `version`, or with none, every release of `package`.
async fn refuse_unusable(
    node: &Node,
    p: &Principal,
    package: &str,
    version: Option<&str>,
) -> Result<String, ApiError> {
    let account = p.account()?;
    node.sys_fresh_from(p.sys_index).await;
    let refusal = node.sys(|s| {
        if s.package_used(package, &account, false).is_none() {
            return Some("no such package");
        }
        version
            .is_some_and(|v| s.release_used(package, v, &account).is_none())
            .then_some("no such version")
    });
    match refusal {
        Some(why) => Err(crate::node::rejected(why)),
        None => Ok(account),
    }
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
) -> ApiResult<Json<PackageList>> {
    operator(&node, &headers)?;
    // An install committed through another node is listed (read index).
    node.sys_fresh().await;
    let packages: Vec<PackageAnswer> = node.sys(|s| {
        s.packages
            .records
            .values()
            .filter_map(|p| package_json(s, p, crate::system::OPERATOR, false))
            .collect()
    });
    Ok(Json(PackageList { packages }))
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
    node.sys_fresh_from(p.sys_index).await;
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
    /// The organization the new key is bound to, shown to its members only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    org: Option<String>,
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
            org: s
                .publisher_of_signer(&record.signer_id)
                .filter(|org| s.member_of(org, account))
                .map(|org| org.to_string()),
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
/// sees the package. Releases the new key signs are then accepted and the old key's are not;
/// the package's pinned instances follow.
async fn package_handover(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(package): Path<String>,
    Json(body): Json<HandoverBody>,
) -> ApiResult<Json<PackageHandover>> {
    let p = installer(&node, &headers).await?;
    let account = p.account()?;
    node.sys_fresh_from(p.sys_index).await;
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
        &node.sys(|s| {
            s.publisher_of_signer(&state.signer_id)
                .cloned()
                .unwrap_or_default()
        }),
    );
    if !proof.proves(&state.signer_id, &message) || !to_proof.proves(&body.to, &message) {
        return Err(ApiError::forbidden(
            "the proofs are not the current key's and the new key's signatures over this handover",
        ));
    }
    let _done = node
        .sys_write(&SystemCmd::HandOverPackage {
            package: package.clone(),
            from: state.signer_id,
            to: body.to,
            cluster,
            proof,
            to_proof,
            actor: account.clone(),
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
        .route("/ops/packages/{package}", delete(ops_package_uninstall))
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
    packages: Vec<PackageAnswer>,
}

/// `GET /packages/{package}/{version}/capabilities`: a release's capability card (the release,
/// its signer, outbound prefixes, the origins its page may connect to, secrets, `uses` and ABI, as the consent page shows each side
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
