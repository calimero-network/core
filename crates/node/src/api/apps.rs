//! The API's routes for the app directory: instances, their metadata, access, transfers and moves.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use crate::node::require_caught_up;

/// `GET /apps/{app}/attestation`'s query: only the nonce, since the app is the path's and
/// the purpose is always `receipts`. Other parameters are ignored, as they always were.
#[derive(Deserialize)]
pub(super) struct AppAttestQuery {
    nonce: String,
}

/// Every replica of an app attests its receipt key over `nonce`: what a user
/// checks to know the whole group holding the app is genuine, and which keys
/// sign its receipts.
async fn app_attestation(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<AppAttestQuery>,
) -> ApiResult<Json<AppAttestations>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let _p = gate(&node, &headers, &app, "*", false).await?;
    let mut replicas = Vec::new();
    for id in &app.replicas {
        let Some(addr) = node.sys(|s| s.fleet.nodes.get(id).map(|n| n.addr.clone())) else {
            continue;
        };
        let doc: Result<Value, String> = async {
            let mut url: url::Url = addr.parse().map_err(|e| format!("{e}"))?;
            url = url.join("attestation").map_err(|e| format!("{e}"))?;
            let _q = url
                .query_pairs_mut()
                .append_pair("nonce", &q.nonce)
                .append_pair("purpose", "receipts");
            node.http
                .get(url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| e.to_string())?
                .json::<Value>()
                .await
                .map_err(|e| e.to_string())
        }
        .await;
        replicas.push(match doc {
            Ok(d) => ReplicaAttestation::Attested {
                node: *id,
                attestation: d,
            },
            Err(e) => ReplicaAttestation::Unreachable {
                node: *id,
                error: e,
            },
        });
    }
    // The cluster, said over the caller's attested channel: what each
    // replica's quote must bind, since the documents came in the clear.
    Ok(Json(AppAttestations {
        app_id,
        cluster: node.config.cluster.clone(),
        replicas,
    }))
}

/// `422 INIT_FAILED`: app `app_id`'s `init` failed with the app log's `error`.
pub(super) fn init_failed(app_id: &str, error: &Value) -> ApiError {
    ApiError::new(422, "INIT_FAILED", "the app's init failed")
        .with_details(json!({ "appId": app_id, "error": error }))
}

/// A release's service name to bundle hash map.
type Services = BTreeMap<String, String>;

/// The bundle an instance of `package` from deployment `id` runs: the
/// release the deployment offers for it (`version`, when given, must be that
/// release), service `service`. `404` for an unknown deployment; `400
/// NOT_OFFERED` for a package or version it does not offer. `CreateApp`
/// checks the offer again where it applies.
pub(crate) async fn offered_bundle(
    node: &Node,
    id: &str,
    package: &str,
    version: Option<&str>,
    service: Option<&str>,
) -> Result<(String, Option<String>, PackageRef), ApiError> {
    // The organizations the serve check reads (the deployment's owner and its
    // offered releases' served orgs) come from their own shards
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let serve = node.deployment_serve_view(id);
    let find = || {
        node.sys(|s| {
            let d = s.deployments.records.get(id)?;
            let mut releases: Vec<(String, Services, Services)> = d
                .apps
                .values()
                .filter(|o| o.package == package && version.is_none_or(|v| v == o.version))
                .filter_map(|o| {
                    // An offer serves only while its owner's side may still use the release.
                    let r = s
                        .offered_release(o)
                        .filter(|r| s.offer_serves_with(d, r, &serve))?;
                    Some((o.version.clone(), r.app_parts().clone(), r.compute.clone()))
                })
                .collect();
            releases.sort_by(|a, b| a.0.cmp(&b.0));
            releases.dedup_by(|a, b| a.0 == b.0);
            Some(releases)
        })
    };
    let releases = match find() {
        Some(r) => r,
        None => {
            crate::node::require_caught_up(node.sys_fresh().await)?;
            find().ok_or_else(|| ApiError::not_found("no such deployment"))?
        }
    };
    let (version, services, compute) = match releases.as_slice() {
        [] => {
            return Err(ApiError::bad_request(
                "NOT_OFFERED",
                &format!(
                    "the deployment does not offer {package}{}",
                    version.map(|v| format!("@{v}")).unwrap_or_default()
                ),
            ))
        }
        [one] => one,
        _ => {
            return Err(ApiError::bad_request(
                "VERSION_REQUIRED",
                &format!("the deployment offers several releases of {package}; name one"),
            ))
        }
    };
    let key = service.unwrap_or_default();
    let release = PackageRef {
        package: package.to_owned(),
        version: version.clone(),
        service: (!key.is_empty()).then(|| key.to_owned()),
        compute: false,
    };
    let found = services
        .get(key)
        .map(|b| (b.clone(), compute.get(key).cloned(), release));
    found.ok_or_else(|| {
        ApiError::bad_request(
            "NO_SUCH_SERVICE",
            &format!("{package}@{version} has no service {key:?}"),
        )
    })
}

/// `400 ORG_REQUIRED`: the creator is in several organizations and named none.
pub(crate) const ORG_REQUIRED: &str = "ORG_REQUIRED";
/// `409 NO_ORGANIZATION`: an `org` instance, and its creator is in no organization.
pub(crate) const NO_ORGANIZATION: &str = "NO_ORGANIZATION";
/// `400 STANDALONE_INSTANCE`: a `standalone` instance names an existing organization.
pub(crate) const STANDALONE_INSTANCE: &str = "STANDALONE_INSTANCE";
/// `400 ORG_INSTANCE`: an `org` instance asks for a new organization.
pub(crate) const ORG_INSTANCE: &str = "ORG_INSTANCE";

/// `account`'s only organization (`member` or above), on fresh state: `None` when it is in
/// none, `400 ORG_REQUIRED` when it is in several.
pub(crate) async fn only_org(node: &Node, account: &str) -> Result<Option<String>, ApiError> {
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let mine: Vec<String> = node.sys(|s| s.orgs_of(account).into_iter().cloned().collect());
    match mine.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one.clone())),
        _ => Err(ApiError::bad_request(
            ORG_REQUIRED,
            "you are in several organizations: name the one this is for (`org`)",
        )),
    }
}

/// `409 NO_ORGANIZATION`: what `needs` asks for an organization the caller is in, and it is in none.
pub(crate) fn no_organization(needs: &str) -> ApiError {
    ApiError::new(
        409,
        NO_ORGANIZATION,
        &format!("{needs}, and you are in none: create one or accept an invite first"),
    )
}

/// The instance mode of `release` (`instanceOrg` in its signed manifest): the one its
/// record keeps, else (a release recorded before the node kept it) its `.mpk`'s. A raw
/// bundle, or a release no longer installed, is `either`.
pub(crate) async fn instance_org_of(
    node: &Node,
    release: Option<&PackageRef>,
) -> Result<calimero_bundle::InstanceOrg, ApiError> {
    let Some(r) = release else {
        return Ok(calimero_bundle::InstanceOrg::Either);
    };
    let Some(v) = node.sys(|s| {
        s.packages
            .records
            .get(&r.package)
            .and_then(|p| p.versions.get(&r.version))
            .cloned()
    }) else {
        return Ok(calimero_bundle::InstanceOrg::Either);
    };
    if let Some(mode) = v.instance_org {
        return Ok(mode);
    }
    crate::consent_page::declared_instance_org(node, &r.package, &v).await
}

/// The name an organization made with an instance gets: the one the request gives, else
/// the instance's own name made to fit ([`crate::system::org_name_fits`]: one line of 1 to
/// 64 characters), else the package's id, else `Instance`.
fn standalone_org_name(
    asked: Option<&NewOrgBody>,
    instance: &str,
    release: Option<&PackageRef>,
) -> String {
    if let Some(n) = asked {
        return n.name.clone();
    }
    let fit = |name: &str| -> Option<String> {
        let one_line: String = name
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let cut: String = one_line
            .trim()
            .chars()
            .take(crate::system::MAX_ORG_NAME_CHARS)
            .collect();
        let cut = cut.trim().to_owned();
        (!cut.is_empty()).then_some(cut)
    };
    fit(instance)
        .or_else(|| release.and_then(|r| fit(&r.package)))
        .unwrap_or_else(|| "Instance".to_owned())
}

/// The organization a new instance (not a unit's member, which joins its instance's)
/// goes into, judged by its release's instance mode:
/// - `standalone`: a new organization, made now (its creator the owner); naming one is
///   `400 STANDALONE_INSTANCE`.
/// - `org`: the one named, else the creator's only one (`member` or above); several is `400
///   ORG_REQUIRED`, none `409 NO_ORGANIZATION`; asking for a new one is `400 ORG_INSTANCE`.
/// - `either`: the one named, a new one when asked for (`newOrg`), else the creator's only
///   one, else (none) a new one; several is `400 ORG_REQUIRED`.
async fn instance_org(
    node: &Node,
    owner: &str,
    body: &CreateAppBody,
    release: Option<&PackageRef>,
) -> Result<String, ApiError> {
    use calimero_bundle::InstanceOrg;
    if body.org.is_some() && body.new_org.is_some() {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "name an organization (`org`) or ask for a new one (`newOrg`), not both",
        ));
    }
    let mode = instance_org_of(node, release).await?;
    let label = release.map_or_else(|| "this bundle".to_owned(), |r| r.package.clone());
    if let Some(org) = &body.org {
        if mode == InstanceOrg::Standalone {
            return Err(ApiError::bad_request(
                STANDALONE_INSTANCE,
                &format!("an instance of {label} comes with an organization of its own: name none"),
            ));
        }
        return Ok(org.clone());
    }
    match (mode, &body.new_org) {
        (InstanceOrg::Org, Some(_)) => {
            return Err(ApiError::bad_request(
                ORG_INSTANCE,
                &format!(
                    "an instance of {label} goes into an organization you are in; it makes none"
                ),
            ))
        }
        (InstanceOrg::Standalone, _) | (InstanceOrg::Either, Some(_)) => {}
        (InstanceOrg::Org | InstanceOrg::Either, None) => match only_org(node, owner).await? {
            Some(one) => return Ok(one),
            None if mode == InstanceOrg::Org => {
                return Err(no_organization(&format!(
                    "an instance of {label} goes into an organization you are in"
                )))
            }
            None => {}
        },
    }
    // A new organization, its creator the owner, approving this node's release.
    let org_id = typed_id::<16>();
    let _made = node
        .sys_write(&SystemCmd::CreateOrg {
            org_id: org_id.clone(),
            name: standalone_org_name(body.new_org.as_ref(), &body.name, release),
            actor: owner.to_owned(),
            release: Some(node.own_release()),
            recovery_key: None,
            at: command_time(node),
            app_team: None,
            capabilities: None,
        })
        .await?;
    Ok(org_id)
}

/// `newOrg` in `POST /apps`: the organization made with the instance.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct NewOrgBody {
    /// Its name ([`crate::system::org_name_fits`]).
    name: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CreateAppBody {
    #[serde(default)]
    name: String,
    /// A bundle hash (a raw upload), or `package` (+ `version`, `service`).
    #[serde(default)]
    bundle: Option<String>,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    service: Option<String>,
    #[serde(default)]
    org: Option<String>,
    /// A new organization for the instance, made with it (its creator the owner), for a
    /// release whose instances may go into a new one (`instanceOrg`: `standalone` or
    /// `either`). Not with `org`.
    #[serde(default)]
    new_org: Option<NewOrgBody>,
    /// Who reaches the instance, as grants (`types::Grant`): the organization or teams of
    /// it, named members and guests (each with an app-defined `scope`), anyone. Absent: the
    /// organization; empty: the owner alone.
    #[serde(default)]
    grants: Option<Vec<crate::types::Grant>>,
    /// Arguments for the app's `init`, as JSON.
    #[serde(default)]
    init_args: Value,
    /// The instance's metadata.
    #[serde(default)]
    metadata: Value,
    /// The deployment to create it from: then `package` names one of the
    /// packages it offers (and `version`, if given, the offered release),
    /// and the instance runs exactly the release it offers.
    #[serde(default)]
    deployment: Option<String>,
    /// For a unit's member created from its instance's deployment: the release the
    /// deployment offers for the instance, which covers the member (`CreateApp {
    /// unit_offer }`). The node's own, never a client's.
    #[serde(skip)]
    unit_offer: Option<PackageRef>,
    /// A unit's member: the release `unit_members` chose for it, which it runs as judged
    /// there. The node's own, never a client's.
    #[serde(skip)]
    unit_release: Option<PackageRef>,
    /// Asked by a session bound to the package's own frontend through the consent page's
    /// install sheet: it runs a release that frontend sees, as `POST /apps` from that
    /// session does. The node's own, never a client's.
    #[serde(skip)]
    from_frontend: bool,
    /// A member an upgrade adds: the instance it joins (`CreateApp { join }`). The node's
    /// own, never a client's.
    #[serde(skip)]
    join: Option<crate::types::UnitJoin>,
}

/// What the consent page's install sheet creates (`install`), in `POST /apps`'s terms.
#[derive(Clone, Debug)]
pub(crate) struct Install {
    pub name: String,
    pub package: String,
    pub version: Option<String>,
    pub deployment: Option<String>,
    pub org: Option<String>,
    pub new_org: Option<String>,
    pub init_args: Value,
    /// Asked from the package's own frontend (a session bound to it).
    pub from_frontend: bool,
}

/// Create the instance an install sheet showed, for `owner`, as `POST /apps` does.
pub(crate) async fn create_installed(
    node: &Arc<Node>,
    p: &Principal,
    owner: String,
    i: Install,
) -> Result<Value, ApiError> {
    let body = CreateAppBody {
        name: i.name,
        bundle: None,
        package: Some(i.package),
        version: i.version,
        service: None,
        org: i.org,
        new_org: i.new_org.map(|name| NewOrgBody { name }),
        grants: None,
        init_args: i.init_args,
        metadata: Value::Null,
        deployment: i.deployment,
        unit_offer: None,
        unit_release: None,
        from_frontend: i.from_frontend,
        join: None,
    };
    create_instance(node, p, owner, body, 0, None).await
}

/// `503` naming organization `org`, which this node holds no copy of, as the one a new
/// instance goes into: [`app_create`] relays the request to a node that holds it, with `org`
/// chosen ([`crate::api::relay::CHOSEN_ORG_HEADER`]).
fn held_elsewhere(org: &str) -> ApiError {
    ApiError::unavailable("the instance's organization is held on other nodes")
        .with_details(json!({ "heldElsewhere": org }))
}

/// `POST /apps`. An instance for an organization this node holds no copy of is made on a
/// node that holds it (`api/relay.rs`): at once when the body names it, else once this node
/// chose it (the account's only or personal organization, or one made for the instance),
/// with the organization it chose, so the other node does not choose again.
async fn app_create(
    State(node): State<Arc<Node>>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    // Read whatever its content type, so held here to what `cap_json_body` holds JSON to.
    if let Err(refusal) = json_fits(&body) {
        return refusal.into_response();
    }
    let chosen = match super::relay::chosen_org(&node, &headers, key).await {
        Ok(chosen) => chosen,
        Err(e) => return e.into_response(),
    };
    let named = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v["org"].as_str().map(str::to_owned));
    let relay = |org: String, chosen: bool| {
        let (node, method, uri, headers, body) = (&node, &method, &uri, &headers, body.clone());
        async move {
            super::relay::for_subject(node, Some(&org), None, method, uri, headers, body, chosen)
                .await
        }
    };
    // Caught up first: the relaying node may have made the organization it chose a moment ago.
    if chosen.is_some() {
        if let Err(behind) = node.require_fresh(None).await {
            return behind.into_response();
        }
    }
    if let Some(org) = chosen.clone().or(named) {
        if let Some(relayed) = relay(org, false).await {
            return relayed;
        }
    }
    match app_create_here(&node, &headers, body.clone(), chosen).await {
        // One relayed here is answered as it is: a place may have been reserved for the app by now,
        // so the relaying node must not take it for a refusal before anything ran.
        Err(e)
            if e.details["heldElsewhere"].is_string()
                && !headers.contains_key(super::relay::RELAYED_HEADER) =>
        {
            let org = e.details["heldElsewhere"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            relay(org, true).await.unwrap_or_else(|| e.into_response())
        }
        answer => answer.into_response(),
    }
}

/// [`app_create`] on this node, in organization `chosen` when a relaying node chose it.
async fn app_create_here(
    node: &Arc<Node>,
    headers: &HeaderMap,
    body: axum::body::Bytes,
    chosen: Option<String>,
) -> ApiResult {
    let node = Arc::clone(node);
    let headers = headers.clone();
    let raw: Value = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    // The single access mode clients before 1.0.0-rc.33 sent is refused, never ignored:
    // read as no grants it would admit the whole organization to an instance the client
    // meant to keep to a few. Judged on the raw body, so `CreateAppBody` (and the API
    // document clients are generated from) never names it.
    if raw.get("access").is_some() {
        return Err(ApiError::bad_request(
            "ACCESS_REMOVED",
            "`access` was replaced by `grants`: name who reaches the instance as a list of grants",
        ));
    }
    let mut body: CreateAppBody = serde_json::from_value(raw)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    if let Some(grants) = &body.grants {
        grants_fit(grants)?;
    }
    let p = signed_in(&node, &headers).await?;
    match p.only_package() {
        // A frontend or a package key makes instances of its own package, already installed.
        Some(pkg) => {
            let (installed, admitted) = node.sys(|s| {
                (
                    s.packages.records.contains_key(pkg),
                    p.origin_admits(s, None),
                )
            });
            if body.bundle.is_some()
                || body.package.as_deref() != Some(pkg)
                || !installed
                || !admitted
            {
                return Err(ApiError::forbidden(
                    "a session opened on an app's frontend, or an API key held to an app, creates instances of that app only",
                ));
            }
        }
        None => {
            let _p = installer(&node, &headers).await?;
        }
    }
    p.settings_write()?;
    if let Some(only) = p.only_org() {
        let mut named = body.org.iter().chain(&chosen);
        if body.new_org.is_some() || named.any(|o| o != only) {
            return Err(ApiError::forbidden(
                "this API key creates instances in its own organization only",
            ));
        }
        body.org = Some(only.to_owned());
    }
    let owner = p.account()?;
    create_instance(&node, &p, owner, body, 0, chosen)
        .await
        .map(Json)
}

/// Refused `403 DEPLOY_NOT_GRANTED` when `owner` may not create an instance from no
/// deployment ([`crate::system::SystemState::creates_outside_offers`]).
async fn outside_offers(
    node: &Node,
    owner: &str,
    release: Option<&PackageRef>,
    now: u64,
) -> Result<(), ApiError> {
    let may = || node.sys(|s| s.creates_outside_offers(owner, release, now));
    if !may() {
        crate::node::require_caught_up(node.sys_fresh().await)?;
        if !may() {
            return Err(crate::node::not_a_deployer());
        }
    }
    Ok(())
}

pub(crate) use calimero_control_plane::limits::MAX_UNIT_DEPTH;

/// Creates one instance for `owner`, after the apps its release creates with it (`uses`
/// with `mode: create`, [`unit_members`]), and waits for its `init`. `depth` counts the
/// instances above this one in its unit.
async fn create_instance(
    node: &Arc<Node>,
    p: &Principal,
    owner: String,
    body: CreateAppBody,
    depth: usize,
    chosen: Option<String>,
) -> Result<Value, ApiError> {
    // Release visibility, publisher and membership are read below: not from a lagging replica.
    node.require_fresh(None).await?;
    let now = command_time(node);
    let app_id = typed_id::<16>();
    let mut held = None;
    let (bundle, compute_bundle, release) = match (&body.deployment, &body.unit_release) {
        // A unit's member: the release `unit_members` chose, nothing else.
        (_, Some(chosen)) => {
            let (bundle, compute) = chosen_parts(node, chosen)?;
            (bundle, compute, Some(chosen.clone()))
        }
        // From a deployment's offer: installed already, and the caller's
        // to run whether or not they see the release otherwise.
        (Some(d), None) => {
            if body.bundle.is_some() {
                return Err(ApiError::bad_request(
                    "BAD_REQUEST",
                    "an instance from a deployment names its package, not a bundle",
                ));
            }
            let package = body.package.as_deref().ok_or_else(|| {
                ApiError::bad_request("BAD_REQUEST", "name the package the deployment offers")
            })?;
            let (bundle, compute, release) = offered_bundle(
                node,
                d,
                package,
                body.version.as_deref(),
                body.service.as_deref(),
            )
            .await?;
            // A unit's member is marked by this node alone (`metadata.unit`), and is not
            // counted against the deployment's cap: no caller marks an instance so.
            if body.metadata.get("unit").is_some() {
                return Err(ApiError::bad_request(
                    "BAD_REQUEST",
                    "`unit` in metadata is the node's: it marks the apps a release creates",
                ));
            }
            // Before anything is made: its place under the deployment's cap, held on root, even with no
            // cap yet ([Instance cap](https://calimero-network.github.io/core/protocol/governance/#instance-cap)).
            if node.feature_logged(crate::system::cluster_version::Feature::InstanceCaps) {
                let _held = node
                    .sys_write(&SystemCmd::ReserveInstance {
                        deployment: d.clone(),
                        app: app_id.clone(),
                        at: now,
                    })
                    .await?;
                held = Some(HeldPlace {
                    node: Arc::clone(node),
                    deployment: d.clone(),
                    app: app_id.clone(),
                    fate: PlaceFate::default(),
                });
            }
            (bundle, compute, Some(release))
        }
        // An app from a release or a bundle.
        (None, None) => {
            // Checked above: a bound session names its own package only.
            let via = if p.bound_app().is_some() || body.from_frontend {
                Via::Frontend
            } else {
                Via::Account
            };
            bundle_named(
                node,
                body.bundle.clone(),
                body.package.as_deref(),
                body.version.as_deref(),
                body.service.as_deref(),
                (&owner, body.org.as_deref()),
                via,
            )
            .await?
        }
    };
    if body.deployment.is_none() {
        outside_offers(node, &owner, release.as_ref(), now).await?;
    }
    // The executor is decided once, here, from the WASM the bundle names (a
    // package's service, or the raw upload), and recorded with the app. A core
    // module (an SDK 0.12 app) makes no app.
    let executor = node.executor_of(&bundle).await?;
    if executor != crate::types::Executor::Component {
        return Err(ApiError::unsupported_bundle());
    }
    // A component's confirm methods are its ABI's, never the request's.
    if serde_json::to_vec(&body.init_args).map_or(0, |a| a.len()) > crate::node::MAX_ARGS_BYTES {
        return Err(crate::node::args_too_large());
    }
    let confirm_methods: Vec<String> = Vec::new();
    // Every instance is in an organization: a unit's member joins its instance's, any
    // other goes where its release's instance mode says (`instance_org`).
    let org = match (&body.org, depth, chosen) {
        (_, 0, Some(chosen)) => chosen,
        (Some(org), 1.., _) => org.clone(),
        _ => instance_org(node, &owner, &body, release.as_ref()).await?,
    };
    // An organization this node holds no copy of is judged where it is held
    // ([`held_elsewhere`]); a unit's members follow their instance there.
    node.await_org_placed(&org).await;
    if depth == 0 && node.reads_org_remotely(&org) {
        return Err(held_elsewhere(&org));
    }
    // The organization's approvals, as of now: a replica without them reads as unrestricted.
    node.require_fresh(Some(&org)).await?;
    let mut replicas = place_for(node, &org, release.as_ref(), &bundle, now).await?;
    // The apps its release creates with it, made first in the same organization, so its
    // `init` can be told their ids.
    let mut init_args = body.init_args;
    #[cfg(feature = "testing")]
    if release
        .as_ref()
        .is_some_and(|r| crate::testing::init_broken(&r.package))
    {
        init_args = json!("not arguments");
    }
    let links = match &release {
        Some(release) => {
            let unit = unit_members(node, release, &owner, body.deployment.as_deref()).await?;
            if unit.is_empty() {
                BTreeMap::new()
            } else {
                if depth >= MAX_UNIT_DEPTH {
                    return Err(unit_too_deep());
                }
                // Members of an instance from a deployment carry the deployment.
                if init_args.get("links").is_some() {
                    return Err(ApiError::bad_request(
                        "BAD_REQUEST",
                        "`links` in initArgs is the node's: it names the apps the release creates",
                    ));
                }
                // The deployment's offer covering the whole unit: the instance's own release
                // at its top, handed down to the members' members.
                let unit_offer = body.deployment.as_ref().map(|_| {
                    body.unit_offer.clone().unwrap_or_else(|| PackageRef {
                        package: release.package.clone(),
                        version: release.version.clone(),
                        service: None,
                        compute: false,
                    })
                });
                let mut links = BTreeMap::new();
                for (name, (package, version)) in unit.members {
                    let member = MemberOf {
                        instance: &body.name,
                        org: &org,
                        grants: body.grants.clone(),
                        deployment: body.deployment.clone(),
                        unit_offer: unit_offer.clone(),
                        from_frontend: body.from_frontend,
                    }
                    .body(&name, package, version, None);
                    let made =
                        boxed(|| create_instance(node, p, owner.clone(), member, depth + 1, None))
                            .await?;
                    let id = made["appId"].as_str().unwrap_or_default().to_owned();
                    let _prev = links.insert(name, id);
                }
                if unit.init_takes_links {
                    if !init_args.is_object() {
                        init_args = json!({});
                    }
                    init_args["links"] = json!(links);
                }
                links
            }
        }
        None => BTreeMap::new(),
    };
    let links_answer = links.clone();
    let joined_by = body.join.is_some().then(|| owner.clone());
    // Order the replica set so the first — the one that initialises the group
    // and so becomes its first leader — is round-robin across the nodes by how
    // many apps already exist, rather than always the lowest id. The first app
    // (index 0) is unchanged; each later one moves along. Done on the leader,
    // before the set is recorded, so every node applies the same order
    // (`crate::placement::order_for_leader`).
    let app_index = node.sys(|s| s.apps.records.len() as u64);
    crate::placement::order_for_leader(&mut replicas, app_index);
    let has_compute = compute_bundle.is_some();
    let components = node.sys(|s| s.components_of(release.as_ref()));
    let access = body.grants.map_or_else(Access::org, Access::new);
    // Bake the organization from its own shard (its tenant group) into the
    // entry: `apply` runs on the root group, which cannot read another shard,
    // so every replica judges the app's membership, capability and grant checks
    // against the organization this read sees
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let baked_org = node.own_copy_of(&org, |o| Box::new(o.clone()))?;
    // Once the instance is proposed its place stays held, through a dropped request too: the log
    // may yet take the entry.
    if let Some(held) = &mut held {
        held.fate.proposed();
    }
    let out = node
        .sys_write(&SystemCmd::CreateApp {
            app: Box::new(crate::types::AppRecord {
                app_id: app_id.clone(),
                name: body.name,
                group: 0,
                bundle,
                owner,
                org,
                access,
                confirm_methods,
                executor,
                replicas,
                created_at: now,
                init_args,
                metadata: body.metadata,
                last_upgrade: None,
                owner_seen_at: None,
                deployment: body.deployment,
                egress_epoch: 0,
                compute_bundle,
                components,
                release,
                restore: None,
                secrets_as_of: None,
                links,
                attached: BTreeMap::new(),
                restore_point: None,
                moved_with: None,
                unrestored: false,
                egress_off: false,
                lineage: None,
                moving: None,
                replicas_epoch: 0,
                embed_sites: Vec::new(),
            }),
            org: baked_org,
            unit_offer: body.unit_offer,
            join: body.join,
        })
        .await;
    // Given back only for an install refused outright; one whose entry may yet be logged
    // (unavailable, timed out) keeps its place until root holds the instance or it expires.
    if let Some(held) = &mut held {
        held.fate.answered(&out);
    }
    let out = out?;
    // Wait for the app's first entry (init) to commit somewhere; a compute-only app's is empty,
    // but its group takes no run before it.
    let deadline = tokio::time::Instant::now() + node.app_start_wait();
    loop {
        match app_ready(node, &app_id).await {
            Some(Ok(())) => break,
            Some(Err(error)) => {
                drop_joined(node, &app_id, joined_by.as_deref()).await;
                return Err(init_failed(&app_id, &error));
            }
            None => {}
        }
        if tokio::time::Instant::now() > deadline {
            drop_joined(node, &app_id, joined_by.as_deref()).await;
            return Err(ApiError::unavailable(
                "the app was created but has not started yet",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(json!(AppCreated {
        app_id,
        group: out["group"].as_u64().unwrap_or_default(),
        replicas: serde_json::from_value(out["replicas"].clone()).unwrap_or_default(),
        compute: has_compute,
        links: links_answer,
    }))
}

/// Whether a write answered `e` was judged and refused, so nothing of it is logged: a
/// client's error, never one that leaves its outcome open (a server's, a timeout).
fn refused_outright(e: &ApiError) -> bool {
    (400..500).contains(&e.status) && e.status != 408
}

/// The place an install holds under its deployment's cap, given back (`ReleaseInstance`) when
/// it fails or is dropped before its instance is logged.
struct HeldPlace {
    node: Arc<Node>,
    deployment: String,
    app: String,
    fate: PlaceFate,
}

/// Whether a [`HeldPlace`] is given back when it is dropped: until its instance is proposed,
/// yes; from then on only when the proposal is refused outright ([`refused_outright`]).
#[derive(Debug, Default)]
struct PlaceFate {
    kept: bool,
}

impl PlaceFate {
    /// The instance is proposed: an entry the log may yet take, even if the request is
    /// dropped before it answers.
    fn proposed(&mut self) {
        self.kept = true;
    }

    /// The proposal answered `out`.
    fn answered<T>(&mut self, out: &Result<T, ApiError>) {
        if let Err(e) = out {
            self.kept = !refused_outright(e);
        }
    }

    const fn given_back(&self) -> bool {
        !self.kept
    }
}

impl Drop for HeldPlace {
    fn drop(&mut self) {
        if !self.fate.given_back() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let node = Arc::clone(&self.node);
        let cmd = SystemCmd::ReleaseInstance {
            deployment: std::mem::take(&mut self.deployment),
            app: std::mem::take(&mut self.app),
        };
        // It expires anyway: a release that fails to log changes nothing else.
        drop(runtime.spawn(async move {
            let _released = node.sys_write(&cmd).await;
        }));
    }
}

/// The replicas a new app of `release` in `org` is placed on at `now`; refused past an unmet
/// release deadline (`CreateApp` asks again) or when no node can run the release.
async fn place_for(
    node: &Node,
    org: &str,
    release: Option<&PackageRef>,
    bundle: &str,
    now: u64,
) -> Result<Vec<u64>, ApiError> {
    if let Some(stall) = node.sys(|s| {
        let governing = s.governing(release, bundle, now);
        s.stalled_for_release(governing, org, now)
    }) {
        return Err(crate::node::stalled(&stall));
    }
    // Only nodes on an approved release (the publisher's, the owner's for an unbound
    // package, or the operator's where the deployment gave it release approvals).
    let approved = node.sys(|s| {
        let governing = s.governing(release, bundle, now);
        s.approved_for_release(governing, org).cloned()
    });
    let min_runtime = node.min_runtime_of(release, bundle).await;
    let replicas = node
        .place(org, approved.as_ref(), now, min_runtime.as_ref())
        .await;
    if replicas.is_empty() {
        if let Some(min) = &min_runtime {
            let nodes = node.sys(|s| s.replica_nodes().map(|n| n.id).collect::<Vec<_>>());
            let short = crate::runtime::short_of(&nodes, &node.runtimes(&nodes).await, min);
            if !short.is_empty() {
                return Err(crate::runtime::refusal(
                    &release_label(release, bundle),
                    min,
                    short,
                ));
            }
        }
        return Err(ApiError::unavailable(
            "no node runs a release this app's owner approved",
        ));
    }
    Ok(replicas)
}

/// `409 UNIT_TOO_DEEP`: a member whose own release creates apps, past [`MAX_UNIT_DEPTH`].
fn unit_too_deep() -> ApiError {
    ApiError::bad_request(
        "UNIT_TOO_DEEP",
        &format!("apps a release creates nest at most {MAX_UNIT_DEPTH} deep"),
    )
}

/// What every member of one instance's unit is made with: the instance's name,
/// organization, grants and deployment.
struct MemberOf<'a> {
    instance: &'a str,
    org: &'a str,
    grants: Option<Vec<crate::types::Grant>>,
    deployment: Option<String>,
    unit_offer: Option<PackageRef>,
    from_frontend: bool,
}

impl MemberOf<'_> {
    /// The body that creates member `name` at `package@version`, joining `join` if given.
    fn body(
        &self,
        name: &str,
        package: String,
        version: String,
        join: Option<crate::types::UnitJoin>,
    ) -> CreateAppBody {
        CreateAppBody {
            name: format!("{}.{name}", self.instance),
            bundle: None,
            unit_release: Some(PackageRef {
                package: package.clone(),
                version: version.clone(),
                service: None,
                compute: false,
            }),
            package: Some(package),
            version: Some(version),
            service: None,
            org: Some(self.org.to_owned()),
            new_org: None,
            grants: self.grants.clone(),
            init_args: Value::Null,
            metadata: json!({ "unit": { "of": self.instance, "as": name } }),
            deployment: self.deployment.clone(),
            unit_offer: self.unit_offer.clone(),
            from_frontend: self.from_frontend,
            join,
        }
    }
}

/// What each member an upgrade of `instance` to `target` adds is made with: organization
/// access only, whatever the instance's grants, and the instance's deployment and offer.
fn added_member_of<'a>(instance: &'a crate::types::AppRecord, target: &PackageRef) -> MemberOf<'a> {
    MemberOf {
        instance: &instance.name,
        org: &instance.org,
        grants: None,
        deployment: instance.deployment.clone(),
        unit_offer: instance.deployment.as_ref().map(|_| PackageRef {
            package: target.package.clone(),
            version: target.version.clone(),
            service: None,
            compute: false,
        }),
        from_frontend: false,
    }
}

/// Judges before any passkey every app an upgrade of `instance` to `target` creates, nested ones
/// and the owner's quota included; answers them by path (`kv`, `kv.index`) with their releases.
pub(crate) async fn judge_adds(
    node: &Node,
    instance: &crate::types::AppRecord,
    target: &PackageRef,
    adds: &BTreeMap<String, (String, String)>,
) -> Result<BTreeMap<String, PackageRef>, ApiError> {
    let member = added_member_of(instance, target);
    let depth = node.sys(|s| s.unit_depth(&instance.app_id)) + 1;
    let mut pending: Vec<(usize, CreateAppBody)> = adds
        .iter()
        .map(|(name, (package, version))| {
            let join = crate::types::UnitJoin {
                app: instance.app_id.clone(),
                name: name.clone(),
            };
            let body = member.body(name, package.clone(), version.clone(), Some(join));
            (depth, body)
        })
        .collect();
    let org = node.org_of(&instance.org);
    let now = command_time(node);
    let prefix = format!("{}.", instance.name);
    let mut made = BTreeMap::new();
    while let Some((depth, body)) = pending.pop() {
        let Some(release) = body.unit_release.clone() else {
            continue;
        };
        let path = body.name.strip_prefix(&prefix).unwrap_or(&body.name);
        let _prev = made.insert(path.to_owned(), release.clone());
        let unit =
            unit_members(node, &release, &instance.owner, body.deployment.as_deref()).await?;
        if !unit.is_empty() && depth >= MAX_UNIT_DEPTH {
            return Err(unit_too_deep());
        }
        let sub = MemberOf {
            instance: &body.name,
            grants: None,
            ..added_member_of(instance, target)
        };
        for (name, (package, version)) in unit.members {
            pending.push((depth + 1, sub.body(&name, package, version, None)));
        }
        let candidate = candidate_record(node, instance, &body, &release)?;
        node.sys(|s| {
            s.create_refusal(
                &candidate,
                org.as_ref(),
                body.unit_offer.as_ref(),
                body.join.as_ref(),
            )
        })
        .map_err(crate::node::rejected)?;
        let _replicas =
            place_for(node, &instance.org, Some(&release), &candidate.bundle, now).await?;
    }
    let room = node.sys(|s| {
        let owned = s
            .apps
            .records
            .values()
            .filter(|a| a.owner == instance.owner)
            .count();
        (s.fleet.quotas.max_apps_per_account as usize).saturating_sub(owned)
    });
    if made.len() > room {
        return Err(crate::node::rejected(crate::system::Rejection::quota(
            "apps",
        )));
    }
    Ok(made)
}

/// The record `CreateApp` would log for `body`, a member of `instance`'s unit at `release`:
/// the instance's, with the member's own name, parts, release and access.
fn candidate_record(
    node: &Node,
    instance: &crate::types::AppRecord,
    body: &CreateAppBody,
    release: &PackageRef,
) -> Result<crate::types::AppRecord, ApiError> {
    let (bundle, compute_bundle) = chosen_parts(node, release)?;
    Ok(crate::types::AppRecord {
        app_id: typed_id::<16>(),
        name: body.name.clone(),
        bundle,
        compute_bundle,
        components: node.sys(|s| s.components_of(Some(release))),
        release: Some(release.clone()),
        access: body.grants.clone().map_or_else(Access::org, Access::new),
        metadata: body.metadata.clone(),
        links: BTreeMap::new(),
        attached: BTreeMap::new(),
        last_upgrade: None,
        restore: None,
        restore_point: None,
        moved_with: None,
        unrestored: false,
        lineage: None,
        // The instance's owner named websites for its own pages, not for a member's.
        embed_sites: Vec::new(),
        ..instance.clone()
    })
}

/// Creates and links each member an upgrade of `instance` to `target` adds (`UnitPlan::adds`);
/// one whose `init` fails is deleted with its link ([`drop_joined`]) and stops the rest.
pub(crate) async fn add_unit_members(
    node: &Arc<Node>,
    p: &Principal,
    instance: &crate::types::AppRecord,
    target: &PackageRef,
    adds: &BTreeMap<String, (String, String)>,
) -> Result<(), ApiError> {
    let depth = node.sys(|s| s.unit_depth(&instance.app_id)) + 1;
    let member = added_member_of(instance, target);
    for (name, (package, version)) in adds {
        let join = crate::types::UnitJoin {
            app: instance.app_id.clone(),
            name: name.clone(),
        };
        let body = member.body(name, package.clone(), version.clone(), Some(join));
        let _made =
            boxed(|| create_instance(node, p, instance.owner.clone(), body, depth, None)).await?;
    }
    Ok(())
}

/// Deletes `app_id`, just made to join a unit as `actor`'s, whose `init` did not succeed: with
/// its link and its own members, so a retry makes it again. An app that joined nothing stays.
async fn drop_joined(node: &Node, app_id: &str, actor: Option<&str>) {
    let Some(actor) = actor else {
        return;
    };
    let cmd = SystemCmd::DeleteApp {
        app_id: app_id.to_owned(),
        actor: actor.to_owned(),
        members: node.sys(|s| s.unit_of(app_id)),
    };
    if let Err(e) = node.sys_write(&cmd).await {
        tracing::warn!(app = %app_id, status = e.status, code = %e.code, "an added member whose init failed stays linked");
    }
}

/// What a release creates with an instance of it: by name, the package and the release of
/// each `create` reference in its signed manifest (`uses`), and whether its `init` takes
/// `links` (then the node passes it the ids).
pub(crate) struct Unit {
    pub members: BTreeMap<String, (String, String)>,
    pub init_takes_links: bool,
}

impl Unit {
    pub(crate) fn is_empty(&self) -> bool {
        self.members.is_empty()
    }
}

/// The app component and compute component of the installed release `r`, a unit member's.
fn chosen_parts(node: &Node, r: &PackageRef) -> Result<(String, Option<String>), ApiError> {
    let (services, compute) = node
        .sys(|s| {
            let v = s
                .packages
                .records
                .get(&r.package)?
                .versions
                .get(&r.version)?;
            Some((v.app_parts().clone(), v.compute.clone()))
        })
        .ok_or_else(|| ApiError::not_found("no such package version"))?;
    let key = r.service.as_deref().unwrap_or_default();
    let bundle = services
        .get(key)
        .cloned()
        .ok_or_else(|| crate::packages::no_such_service(&r.package, &r.version, key, &services))?;
    Ok((bundle, compute.get(key).cloned()))
}

/// The [`Unit`] of `release`, read from its verified manifest and embedded ABI. Each
/// member's release is the one its lock pinned (`uses.version`), else the newest installed
/// release of the package inside its range, among those `creator` may use, the release's
/// own signer published, or someone acting for the owner of `deployment` (the instance's)
/// may use; a package with none is `409 USES_NOT_INSTALLED`, naming what to install.
pub(crate) async fn unit_members(
    node: &Node,
    release: &crate::system::PackageRef,
    creator: &str,
    deployment: Option<&str>,
) -> Result<Unit, ApiError> {
    let Some(version) = node.sys(|s| {
        s.packages
            .records
            .get(&release.package)
            .and_then(|p| p.versions.get(&release.version))
            .cloned()
    }) else {
        return Ok(Unit {
            members: BTreeMap::new(),
            init_takes_links: false,
        });
    };
    let card = crate::consent_page::release_capabilities(
        node,
        &release.package,
        &version,
        release.service.as_deref(),
    )
    .await?;
    // The card is the node's own (`release_capabilities`); a `uses` it holds
    // that does not read would create the instance without its unit.
    let uses: BTreeMap<String, calimero_bundle::BundleUse> = match &card["uses"] {
        Value::Null => BTreeMap::new(),
        v => serde_json::from_value(v.clone())
            .map_err(|e| ApiError::internal(&format!("the release's uses do not read: {e}")))?,
    };
    let init_takes_links = card["abi"]["methods"]["init"]["params"]
        .as_array()
        .is_some_and(|ps| ps.iter().any(|p| p[0] == "links"));
    let mut members = BTreeMap::new();
    for (name, u) in uses {
        if u.mode != calimero_bundle::UseMode::Create {
            continue;
        }
        let range = semver::VersionReq::parse(&u.range)
            .map_err(|e| ApiError::bad_request("BAD_USES", &e.to_string()))?;
        // The used release's serving organizations come from their own shards
        // (their tenant groups), so a member sees a private used release their
        // organization serves
        // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        let used_orgs = node.release_org_view(&u.package);
        let serve = deployment
            .map(|d| node.deployment_serve_view(d))
            .unwrap_or_default();
        let installed: Vec<String> = node.sys(|s| {
            let same_signer = s.same_signer(&release.package, &u.package);
            let serves = |v: &crate::system::PackageVersion| {
                deployment
                    .and_then(|d| s.deployments.records.get(d))
                    .is_some_and(|d| s.offer_serves_with(d, v, &serve))
            };
            s.packages
                .records
                .get(&u.package)
                .map(|p| {
                    p.versions
                        .iter()
                        .filter(|(_, v)| {
                            same_signer || s.sees_release_with(v, creator, &used_orgs) || serves(v)
                        })
                        .map(|(k, _)| k.clone())
                        .collect()
                })
                .unwrap_or_default()
        });
        let chosen = match &u.version {
            Some(v) if installed.contains(v) => Some(v.clone()),
            Some(_) => None,
            None => installed
                .iter()
                .filter_map(|v| semver::Version::parse(v).ok().map(|p| (p, v)))
                .filter(|(p, _)| range.matches(p))
                .max_by(|a, b| a.0.cmp(&b.0))
                .map(|(_, v)| v.clone()),
        };
        let Some(chosen) = chosen else {
            return Err(ApiError::new(
                409,
                "USES_NOT_INSTALLED",
                &format!(
                    "{}@{} creates {name} from {} {}, which is not installed here: install {}",
                    release.package,
                    release.version,
                    u.package,
                    u.version.as_deref().unwrap_or(&u.range),
                    u.package,
                ),
            ));
        };
        let _prev = members.insert(name, (u.package, chosen));
    }
    Ok(Unit {
        members,
        init_takes_links,
    })
}

/// How long creating an app waits for its `init` to commit before answering `503 UNAVAILABLE`
/// (the app stays created, and `init` keeps being retried).
pub(crate) const APP_START_WAIT: Duration = Duration::from_secs(30);

/// Whether the app has run `init`, asking a replica if this node hosts none.
/// Whether the app's init has committed: `None` not yet, `Some(Err(why))` failed.
pub async fn app_ready(node: &Node, app_id: &str) -> Option<Result<(), Value>> {
    if let Some(g) = node.hosted(app_id) {
        return g.read_local(|m, _| init_state(&m.state));
    }
    let app = node.app(app_id).await.ok()?;
    let addr = node.other_replica(&app)?;
    let v = node
        .peer_forward(&addr, "internal/app-ready", &json!({ "appId": app_id }))
        .await
        .ok()?;
    match (v.get("ready").and_then(Value::as_bool), v.get("initError")) {
        (_, Some(e)) if !e.is_null() => Some(Err(e.clone())),
        (Some(true), _) => Some(Ok(())),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppListQuery {
    /// Only instances of this package (any version).
    #[serde(default)]
    package: Option<String>,
    /// Only instances running this bundle.
    #[serde(default)]
    bundle: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

async fn app_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<AppListQuery>,
) -> ApiResult<Json<AppList>> {
    let page = PageQuery {
        cursor: q.cursor.clone(),
        limit: q.limit.clone(),
    };
    let (limit, after) = (page.limit()?, page.after()?);
    let p = principal(&node, &headers).await?;
    let account = p
        .as_ref()
        .and_then(|p| p.caller.account().map(str::to_owned));
    let bound = p.as_ref().and_then(|p| p.bound_app().map(str::to_owned));
    let reader = crate::report::Reader::Account(account.as_deref().unwrap_or_default());
    let key = p.as_ref().and_then(|p| p.api_key.clone());
    // Each app's organization, read from its shard, for the reach filter below.
    let org_recs: std::collections::HashMap<crate::types::OrgId, crate::types::Org> = node
        .sys(|s| {
            s.apps
                .records
                .values()
                .map(|a| a.org.clone())
                .collect::<std::collections::BTreeSet<_>>()
        })
        .into_iter()
        .filter_map(|o| node.org_of(&o).map(|r| (o, r)))
        .collect();
    let apps: Vec<AppEntry> = node.sys(|s| {
        s.apps
            .records.values()
            .filter(|a| {
                key.as_ref()
                    .is_none_or(|k| s.key_admits(k, a))
            })
            .filter(|a| !a.access.anyone() || account.as_deref() == Some(a.owner.as_str()))
            .filter(|a| match &p {
                Some(p) => p.reaches(s, a, org_recs.get(&a.org)),
                None => s.may_reach(a, None, org_recs.get(&a.org)),
            })
            .filter(|a| p.as_ref().is_none_or(|p| p.origin_admits(s, Some(&a.app_id))))
            .filter(|a| q.bundle.as_ref().is_none_or(|b| *b == a.bundle))
            .map(|a| (a, crate::report::release_of_app(s, a, reader)))
            // Releases may share a WASM: filter by the release the row names, not the bundle's.
            .filter(|(_, release)| {
                [&bound, &q.package].into_iter().flatten().all(|pkg| {
                    release.as_ref().is_some_and(|r| r.package == *pkg)
                })
            })
            .map(|(a, release)| AppEntry {
                app_id: a.app_id.clone(),
                name: a.name.clone(),
                owner: a.owner.clone(),
                org: a.org.clone(),
                bundle: a.bundle.clone(),
                package: release.as_ref().map(|r| r.package.clone()),
                version: release.as_ref().map(|r| r.version.clone()),
                deployment: a.deployment.clone(),
            })
            .collect()
    });
    let (items, next) = crate::report::page_of(apps, after.as_deref(), limit, |a| a.app_id.clone());
    Ok(Json(AppList { items, next }))
}

/// Delete an app instance (owner or org admin), with its whole unit (`members`); a unit's member
/// goes alone only when spare (`SystemState::spare_member`), else `409 UNIT_MEMBER`.
async fn app_delete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    p.within(&node, &app)?;
    let (instance, unit) = node.sys(|s| {
        (
            s.unit_parent(&app_id)
                .filter(|_| {
                    !(s.cluster_brings(crate::system::cluster_version::Feature::UnitJoin)
                        && s.spare_member(&app_id))
                })
                .map(str::to_owned),
            s.unit_of(&app_id),
        )
    });
    if let Some(instance) = instance {
        let refused = ApiError::new(
            409,
            "UNIT_MEMBER",
            &format!("this app is a member of instance {instance}'s unit: delete the instance"),
        );
        return Err(hidden_from(&node, &app, Some(&account), refused));
    }
    let _ok = node
        .sys_write(&SystemCmd::DeleteApp {
            app_id: app_id.clone(),
            actor: account,
            members: unit.clone(),
        })
        .await?;
    Ok(Json(json!(AppDeleted {
        app_id,
        deleted: true,
        members: unit,
    })))
}

async fn app_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    // Judged under the read-index lease as `gate` is, and again on rounds of its own when it
    // refuses, so an app made reachable through another node a moment ago is not answered
    // `404` for the lease ([`Node::leased`]).
    let (app, p) = node
        .leased(|| async {
            let p = principal(&node, &headers).await?;
            // Only a signed-in account reaches an app: anyone else is answered as if it did not
            // exist. The record is read after both rounds, so the one answered is the fresh one.
            let sys_index = p.as_ref().and_then(|p| p.sys_index);
            let (app, fresh) = node.fresh_app(&app_id, sys_index).await?;
            if let Some(p) = &p {
                crate::node::require_caught_up(fresh)?;
                p.within(&node, &app)?;
            }
            require_reached(&node, &app, p.as_ref())?;
            Ok((app, p))
        })
        .await?;
    let account = p.as_ref().and_then(|p| p.caller.account());
    // Its public links are its managers' to see.
    let morg = node.org_of(&app.org);
    let manages = account.is_some_and(|a| node.sys(|s| s.manages_grants(&app, a, morg.as_ref())));
    let mut app = app;
    if !manages {
        app.access = app.access.without_links();
    }
    let mut v = serde_json::to_value(&app).unwrap_or_default();
    // A guest sees none of the organization's people: only their own grant; a site's session,
    // reaching it through the site grant alone, only that grant.
    let org = node.org_of(&app.org);
    // A member who does not manage its grants sees the grants that name no person and their
    // own, never another person's: who else reaches it is its managers' to see.
    let shown = node.sys(|s| match account {
        Some(a) if s.is_guest(&app, a, org.as_ref()) => Some(app.access.only(a)),
        _ if !s.may_reach(&app, account, org.as_ref()) => {
            Some(Access::new(vec![crate::types::Grant::Site]))
        }
        Some(a) if !manages => Some(Access::new(
            app.access
                .grants()
                .iter()
                .filter(|g| match g {
                    crate::types::Grant::Account { account, .. } => account == a,
                    _ => true,
                })
                .cloned()
                .collect(),
        )),
        _ => None,
    });
    if let Some(grants) = shown {
        v["grants"] = json!(grants);
    }
    if let Some(o) = v.as_object_mut() {
        o.retain(|field, _| !INTERNAL_APP_FIELDS.contains(&field.as_str()));
    }
    // The arguments `init` ran with are its managers' to read: an owner may have set them
    // to anything, a key or a partner's name among them.
    if !manages {
        if let Some(o) = v.as_object_mut() {
            o.remove("initArgs");
        }
    }
    Ok(Json(v))
}

/// The fields of an app's record no answer holds, kept out of `#App` too.
pub(super) const INTERNAL_APP_FIELDS: &[&str] = &["movedWith", "unrestored"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AppInviteBody {
    /// How long it lasts (default 7 days, at most `MAX_APP_INVITE_TTL_SECS`).
    #[serde(default)]
    ttl_secs: Option<u64>,
    /// How many accounts it admits (default 1, at most `MAX_APP_INVITE_USES`).
    #[serde(default)]
    uses: Option<u32>,
    /// What the grant it makes lets its redeemer do inside the app, in the app's own terms
    /// (`Grant::Account`'s `scope`): opaque JSON of at most `MAX_GRANT_SCOPE_BYTES`, which the
    /// app reads for its caller. Absent: the app's whole.
    #[serde(default)]
    scope: Option<Value>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// The instance's switches, judged before an invite is minted: who may, and that it takes
/// guests. `404` to whoever does not reach it.
fn refuse_app_invite(
    node: &Node,
    app: &crate::types::AppRecord,
    actor: &str,
) -> Result<(), ApiError> {
    let org = node.org_of(&app.org);
    node.sys(|s| {
        if !s.may_reach(app, Some(actor), org.as_ref()) {
            return Err(ApiError::not_found("no such app"));
        }
        if !s.manages_grants(app, actor, org.as_ref()) {
            return Err(ApiError::forbidden(
                "only whoever may change the instance's access invites its guests",
            ));
        }
        Ok(())
    })
}

/// Mint an instance invite: whoever manages the instance's guests, with their passkey over
/// the invite's key and terms (`412` first). The first request makes the token and keeps it
/// with the challenge; the log records only the token's public key.
async fn app_invite_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<AppInviteBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    refuse_app_invite(&node, &app, &actor)?;
    let ttl = body.ttl_secs.unwrap_or(7 * 24 * 3600);
    let uses = body.uses.unwrap_or(1);
    if ttl == 0 || ttl > crate::system::MAX_APP_INVITE_TTL_SECS {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "ttlSecs is 1 to 7776000 (90 days)",
        ));
    }
    if uses == 0 || uses > crate::system::MAX_APP_INVITE_USES {
        return Err(ApiError::bad_request("BAD_REQUEST", "uses is 1 to 1000"));
    }
    if body
        .scope
        .as_ref()
        .is_some_and(|v| !crate::types::scope_fits(v))
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "scope is at most 256 bytes of JSON",
        ));
    }
    let now = command_time(&node);
    let token = format!("inv_{}", b64url(&random::<24>()));
    let invite = crate::types::AppInvite {
        app: app_id.clone(),
        expires_at: now + ttl,
        uses_left: uses,
        created_by: actor.clone(),
        created_at: now,
        scope: body.scope,
    };
    let args = crate::system::app_invite_args(&crate::proof::invite_key(&token), &invite);
    let c = consent_minted(
        &node,
        &p,
        &app_id,
        "__create_app_invite",
        &args,
        Some(json!(token)),
        body.confirm,
    )
    .await?;
    // The retry records the invite the approval names, minted by the first request.
    let token = c
        .carry
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_request("WRONG_CHALLENGE", "not an invite approval"))?;
    let invite_key = crate::proof::invite_key(&token);
    let expires_at = c
        .args
        .get("expiresAt")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let invite = crate::types::AppInvite {
        expires_at,
        created_at: expires_at.saturating_sub(ttl),
        ..invite
    };
    if crate::system::app_invite_args(&invite_key, &invite) != c.args {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "the approval was for a different call",
        ));
    }
    let _ok = node
        .sys_write(&SystemCmd::CreateAppInvite {
            invite_key,
            invite,
            actor,
            consent: c.consent,
        })
        .await?;
    Ok(Json(json!(AppInviteMade { token })))
}

/// The instance's pending invites, for whoever manages its guests: key, uses left, expiry,
/// creator; never a token (the log never had one). `404` to anyone else.
async fn app_invite_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    let app_id = node.canonical_app_id(&app_id);
    let p = signed_in(&node, &headers).await?;
    let actor = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    p.within(&node, &app)?;
    let now = now_secs();
    let org = node.org_of(&app.org);
    node.sys(|s| {
        if !s.may_reach(&app, Some(&actor), org.as_ref())
            || !s.manages_grants(&app, &actor, org.as_ref())
        {
            return Err(ApiError::not_found("no such app"));
        }
        let invites: Vec<AppInviteView> = s
            .apps
            .app_invites
            .iter()
            .filter(|(_, i)| i.app == app_id)
            .map(|(k, i)| AppInviteView {
                invite_key: k.clone(),
                uses_left: i.uses_left,
                expires_at: i.expires_at,
                expired: i.expires_at <= now,
                created_by: i.created_by.clone(),
                created_at: i.created_at,
                scope: i.scope.clone(),
            })
            .collect();
        let (items, next) =
            crate::report::page_of(invites, after.as_deref(), limit, |i| i.invite_key.clone());
        Ok(Json(json!(AppInviteList { items, next })))
    })
}

/// Withdraw an instance invite: its creator or whoever manages the instance's guests, with
/// their passkey (`412` first). One the caller may not see is `404`.
async fn app_invite_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, key)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    let org = node.org_of(&app.org);
    let visible = node.sys(|s| {
        s.apps.app_invites.get(&key).is_some_and(|i| {
            i.app == app_id
                && (i.created_by == actor || s.manages_grants(&app, &actor, org.as_ref()))
        })
    });
    if !visible {
        return Err(ApiError::not_found(crate::system::APP_INVITE_GONE));
    }
    let args = json!({ "inviteKey": key });
    let consent = consent(
        &node,
        &p,
        &app_id,
        "__revoke_app_invite",
        &args,
        body.and_then(|Json(b)| b.confirm),
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::RevokeAppInvite {
            app_id,
            invite_key: key,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccessBody {
    /// Who reaches the instance, as grants (`types::Grant`); empty: the owner alone.
    grants: Vec<crate::types::Grant>,
}

/// `400` for a grant list larger than an instance holds, before it is proposed; the rest is
/// judged where it applies (`SystemState::check_grants`).
fn grants_fit(grants: &[crate::types::Grant]) -> Result<(), ApiError> {
    if grants.len() > crate::types::MAX_GRANTS {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "an instance holds at most 1018 grants",
        ));
    }
    Ok(())
}

async fn app_access(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<AccessBody>,
) -> ApiResult {
    grants_fit(&body.grants)?;
    let access = Access::new(body.grants);
    let app_id = node.canonical_app_id(&app_id);
    let p = person(&node, &headers).await?;
    let account = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    p.within(&node, &app)?;
    // A package-bound session moves its package's app between its package's
    // teams only (a channel made private, or back to the app team).
    match (&app.org, app.access.grants(), access.grants()) {
        (
            org,
            [crate::types::Grant::Team { team: from }],
            [crate::types::Grant::Team { team: to }],
        ) => {
            p.within_team(&node, org, from, OwnTeam::AppTeamOrBelow)
                .await?;
            p.within_team(&node, org, to, OwnTeam::AppTeamOrBelow)
                .await?;
        }
        _ => p.unbound()?,
    }
    let org = node.own_copy_of(&app.org, |o| Box::new(o.clone()))?;
    let _ok = node
        .sys_write(&SystemCmd::SetAccess {
            app_id,
            access,
            actor: account,
            org,
        })
        .await?;
    Ok(Json(json!({})))
}

/// `refused`, or to an account that does not reach `app` the answer to an app
/// that does not exist (`404 no such app`), as `GET /apps/{app}` answers it:
/// a write refused on an instance it cannot see tells it nothing more. A member of the app's
/// organization is told `503`, as its access may be what this node does not have yet.
pub(crate) fn hidden_from(
    node: &Node,
    app: &crate::types::AppRecord,
    account: Option<&str>,
    refused: ApiError,
) -> ApiError {
    let member = || account.is_some_and(|a| node.member_of_fresh(&app.org, a));
    if reaches(node, app, account, None) || (refused.status == 503 && member()) {
        refused
    } else {
        ApiError::not_found("no such app")
    }
}

/// Delete an organization, its teams, invites and apps: the owner's, with a
/// passkey assertion over this exact deletion (a 412 asks for it).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TransferBody {
    to: String,
    /// Transfer as this joint account, of which the caller is a member.
    #[serde(default)]
    joint_account: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Hand an app to another account: the owner's (of an organization's app,
/// while a member of it) or an organization admin's, with a passkey assertion
/// over this transfer (412 first). Who then upgrades the app, and so which
/// code reads its data, is the new owner's.
async fn app_transfer(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<TransferBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let p = joint::as_joint(&node, p, body.joint_account.as_deref())?;
    let actor = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    if !manages_app(&node, &app, Some(&actor)) {
        let refused = ApiError::forbidden(crate::system::ONLY_MANAGERS_TRANSFER);
        return Err(hidden_from(&node, &app, Some(&actor), refused));
    }
    // An organization's app goes only to a member of it: refused before the passkey is
    // asked for (`TransferApp` refuses it too).
    if !node.sys_with_org(&app.org, |_, o| {
        o.and_then(|o| o.role(&body.to))
            .is_some_and(|r| r >= crate::types::OrgRole::Member)
    }) {
        return Err(crate::node::rejected(crate::system::NEW_OWNER_NOT_A_MEMBER));
    }
    let consent = consent(
        &node,
        &p,
        &app_id,
        "__transfer",
        &json!({ "to": body.to }),
        body.confirm,
    )
    .await?;
    let org = node.own_copy_of(&app.org, |o| Box::new(o.clone()))?;
    let done = node
        .sys_write(&SystemCmd::TransferApp {
            app_id: app_id.clone(),
            to: body.to.clone(),
            actor,
            consent,
            org,
        })
        .await?;
    if app.executor == crate::types::Executor::Component {
        node.end_transferred_jobs(&app_id).await;
    }
    Ok(Json(done))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MoveBody {
    to_org: String,
    #[serde(default)]
    bring_members: bool,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Move an app to another organization (`SystemCmd::MoveApp`), its data
/// where it is: whoever manages it where it is now, as an admin or the owner
/// of the target, with a passkey assertion over this move (412 first).
/// Answers where it went, its access there, whether an app team was made,
/// the accounts brought in and the invites revoked.
async fn app_move(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<MoveBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    let app = node.app(&app_id).await?;
    // Both organizations' own state is judged below: as of rounds begun now, root's included.
    // The relay chose this node for the app's organization; the target's this node may hold no
    // copy of, and then asks its tenant group's leader for the actor's standing in it
    // ([An organization a node holds no copy of](https://calimero-network.github.io/core/protocol/reads/#an-organization-a-node-holds-no-copy-of)).
    node.require_fresh(Some(&app.org)).await?;
    node.await_org_placed(&body.to_org).await;
    let to_org = if node.reads_org_remotely(&body.to_org) {
        node.org_from_leader(&body.to_org, &[actor.as_str()], true)
            .await
            .ok_or_else(|| {
                ApiError::unavailable("the target organization's leader did not answer")
            })?
    } else {
        node.require_fresh(Some(&body.to_org)).await?;
        node.org_of(&body.to_org)
    };
    // Moved during the waits: the round was the former organization's.
    let now = node.app(&app_id).await?;
    let left = node.left_unseen(&app_id);
    if left && now.org == body.to_org && node.sys(|s| s.is_org_admin(to_org.as_ref(), &actor)) {
        return Err(crate::node::rejected(crate::system::MOVE_WAITS));
    }
    require_caught_up(now.org == app.org && !left)?;
    let app = now;
    if !manages_app(&node, &app, Some(&actor)) {
        let refused = ApiError::forbidden(crate::system::ONLY_MANAGERS_MOVE);
        return Err(hidden_from(&node, &app, Some(&actor), refused));
    }
    if !node.sys(|s| s.is_org_admin(to_org.as_ref(), &actor)) {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_MOVE_IN));
    }
    // Before the passkey step-up: a node that could not apply it refuses it anyway. Below that
    // version the target takes the app as it was read here, whatever its source changed since.
    let waits = node
        .require_features(&[crate::system::cluster_version::Feature::WaitingMoves])
        .await;
    #[cfg(feature = "testing")]
    let at_once = waits.is_err() && crate::testing::moves_at_once(&node.config.data_dir);
    #[cfg(not(feature = "testing"))]
    let at_once = false;
    if !at_once {
        waits?;
    }
    let args = crate::system::move_app_args(&body.to_org, body.bring_members);
    let consent = consent(&node, &p, &app_id, "__move", &args, body.confirm).await?;
    // The move applies on the target's tenant group, judged against the app and
    // its source as the source's tenant holds them; then the source lets the app
    // go, under the same consent.
    let source = node.own_copy_of(&app.org, crate::types::Org::clone)?;
    let accounts = source
        .as_ref()
        .map(|o| {
            node.sys(|s| {
                o.members
                    .keys()
                    .filter_map(|a| s.accounts.records.get(a))
                    .collect()
            })
        })
        .unwrap_or_default();
    let (baked_app, source) = (Some(Box::new(app.clone())), source.map(Box::new));
    // Root's accounting the target judges the move's quotas by.
    let payer = Some(node.sys(|s| {
        // The scopes the move can enter: the target's payer pool, and its share of one.
        let moved = crate::types::AppRecord {
            org: body.to_org.clone(),
            ..app.clone()
        };
        let to_payer = s.quota_payer(&moved);
        let to_key = s
            .customer_of(&moved)
            .map(|c| calimero_control_plane::usage::share_key(&to_payer, &c));
        let in_scope = |keys: &[String]| {
            keys.iter()
                .any(|k| *k == to_payer || Some(k) == to_key.as_ref())
        };
        let keys_of = |id: &str| {
            s.apps
                .records
                .get(id)
                .map(|a| s.share_keys(a))
                .unwrap_or_default()
        };
        let from = s.quota_payer(&app);
        Box::new(crate::system::MovePayer {
            app_file_bytes: s
                .apps
                .app_file_bytes
                .iter()
                .filter(|(id, _)| **id == app_id || in_scope(&keys_of(id)))
                .map(|(id, n)| (id.clone(), *n))
                .collect(),
            payer_file_bytes: s
                .apps
                .payer_file_bytes
                .iter()
                .filter(|(p, _)| **p == to_payer || Some(*p) == to_key.as_ref() || **p == from)
                .map(|(p, n)| (p.clone(), *n))
                .collect(),
            compute: s
                .compute
                .runs
                .iter()
                .filter(|(id, slots)| {
                    **id == app_id || slots.values().any(|slot| slot.payer == to_payer)
                })
                .map(|(id, slots)| (id.clone(), slots.clone()))
                .collect(),
        })
    }));
    #[cfg(feature = "testing")]
    crate::testing::park_org_move(&node.config.data_dir, 0).await;
    let from = app.org.clone();
    let nonce = b64url(&random::<16>());
    let judge = SystemCmd::MoveApp {
        app_id: app_id.clone(),
        to_org: body.to_org.clone(),
        actor: actor.clone(),
        consent: consent.clone(),
        bring_members: body.bring_members,
        nonce: nonce.clone(),
        app: baked_app,
        source,
        accounts,
        payer,
        waits: !at_once,
    };
    let release = SystemCmd::ReleaseApp {
        app_id: app_id.clone(),
        to_org: body.to_org.clone(),
        actor,
        consent,
        bring_members: body.bring_members,
        judged: None,
    };
    #[cfg(feature = "testing")]
    if at_once {
        return move_at_once(node, judge, release).await;
    }
    let ends = crate::node::org_moves::Move {
        app_id,
        from,
        to: body.to_org,
        nonce,
    };
    // A task of its own: a caller who leaves does not stop a move half way.
    let moved = tokio::spawn(move_to_org(node, judge, release, ends));
    moved
        .await
        .map_err(|e| ApiError::internal(&e.to_string()))?
}

/// [`app_move`] as a node of an earlier release makes it (`testing::move_at_once`): the first write
/// is the landing.
#[cfg(feature = "testing")]
async fn move_at_once(node: Arc<Node>, judge: SystemCmd, release: SystemCmd) -> ApiResult {
    let mut moved = node.sys_write(&judge).await?;
    crate::testing::park_org_move(&node.config.data_dir, 1).await;
    let released = node.sys_write(&release).await?;
    moved["revokedInvites"] = released["revokedInvites"].clone();
    if let SystemCmd::ReleaseApp { to_org, .. } = &release {
        node.remirror(to_org).await;
    }
    Ok(Json(moved))
}

/// The writes of [`app_move`]: the target judges the move, the source lets the app go, and it
/// lands.
async fn move_to_org(
    node: Arc<Node>,
    judge: SystemCmd,
    mut release: SystemCmd,
    m: crate::node::org_moves::Move,
) -> ApiResult {
    let answer = node.sys_write(&judge).await?;
    #[cfg(feature = "testing")]
    crate::testing::park_org_move(&node.config.data_dir, 1).await;
    let SystemCmd::ReleaseApp { to_org, judged, .. } = &mut release else {
        return Err(ApiError::internal("a move is released by a ReleaseApp"));
    };
    let to_org = to_org.clone();
    *judged = serde_json::from_value(answer).map_err(|e| ApiError::internal(&e.to_string()))?;
    let released = node.release(&m, &release).await;
    #[cfg(feature = "testing")]
    crate::testing::park_org_move(&node.config.data_dir, 2).await;
    // What a move ended beside this task does not answer.
    let mut moved = json!({
        "appId": m.app_id, "from": m.from, "org": m.to, "grants": [], "created": false, "added": []
    });
    let Some(landed) = node.end_move(m, released.is_ok()).await? else {
        let ended = crate::node::rejected(crate::system::MOVE_ENDED);
        return Err(released.err().unwrap_or(ended));
    };
    for (field, value) in landed.as_object().into_iter().flatten() {
        moved[field] = value.clone();
    }
    // The source revoked its own invites the app's team no longer needs.
    moved["revokedInvites"] = released.map_or(json!(0), |r| r["revokedInvites"].clone());
    // The target's mirror could not take the app while root's named the
    // source; now it can.
    node.remirror(&to_org).await;
    Ok(Json(moved))
}

async fn app_metadata(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<MetadataBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = signed_in(&node, &headers).await?;
    let actor = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    p.within(&node, &app)?;
    p.settings_write()?;
    let org = node.own_copy_of(&app.org, |o| Box::new(o.clone()))?;
    let _ok = node
        .sys_write(&SystemCmd::SetAppMetadata {
            app_id,
            metadata: body.metadata,
            actor,
            org,
        })
        .await?;
    Ok(Json(json!({})))
}

/// [`gate`], then only for whoever [`manages_app`]: one who can't reach the app learns nothing
/// of it (404). Judged as one check, so a refusal is judged again on rounds of its own.
async fn managed(
    node: &Node,
    headers: &HeaderMap,
    app: &crate::types::AppRecord,
    refusal: &str,
) -> Result<(), ApiError> {
    node.leased(|| async {
        let p = gate(node, headers, app, "*", false).await?;
        if manages_app(node, app, p.caller.account()) {
            Ok(())
        } else {
            Err(ApiError::forbidden(refusal))
        }
    })
    .await
}

/// A component app's xcalls: messages waiting in its outbox and its dead letters, newest
/// last. The app's owner's or an org admin's, from a replica.
async fn app_xcalls(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    managed(
        &node,
        &headers,
        &app,
        "only the app's owner or an org admin reads its xcalls",
    )
    .await?;
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::unsupported_engine());
    }
    let replica: crate::component::ReplicaXcalls =
        serde_json::from_value(node.app_xcalls(&app).await?)
            .map_err(|_| ApiError::unavailable("no replica answered"))?;
    Ok(Json(json!(replica.page(after.as_deref(), limit))))
}

/// What the app's storage holds: keys, bytes, the bytes of its files, and when it last
/// committed a write (Unix seconds; `null` before its first).
async fn app_storage(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let _p = gate(&node, &headers, &app, "*", false).await?;
    let stats = node.storage_stats(&app).await?;
    let last_write = node.last_write_ms(&app).await;
    Ok(Json(json!(AppStorage {
        keys: stats.keys,
        bytes: stats.bytes,
        blob_bytes: stats.blob_bytes,
        last_write_at: last_write.map(|ms| ms / 1000),
    })))
}

/// The ABI the app's bundle embeds; `null` for none.
async fn app_abi(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let _p = gate(&node, &headers, &app, "*", false).await?;
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::unsupported_engine());
    }
    // The ABI the component embeds (its `calimero:abi` section), of the
    // bundle the app group runs.
    let bundle = node.running_bundle(&app);
    let wasm = node.bundle_wasm(&bundle).await?;
    let abi = crate::component::embedded_abi(&wasm);
    Ok(Json(json!(AppAbi { bundle, abi })))
}

/// The app's OpenAPI document, generated from the ABI of the bundle the app group runs
/// (`calimero_app_abi::openapi`), under the access `app_abi` has.
async fn app_openapi(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let _p = gate(&node, &headers, &app, "*", false).await?;
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::unsupported_engine());
    }
    let bundle = node.running_bundle(&app);
    let wasm = node.bundle_wasm(&bundle).await?;
    let Some(abi) = crate::component::embedded_abi(&wasm) else {
        return Err(ApiError::not_found("this app's bundle embeds no ABI"));
    };
    let abi = calimero_app_abi::AppAbi::from_json(&abi)
        .map_err(|e| ApiError::new(422, "BAD_ABI", &format!("the app's ABI: {e}")))?;
    let info = calimero_app_abi::openapi::Info {
        title: app.name.clone(),
        version: bundle,
        app: Some(app_id),
    };
    Ok(Json(json!(AppOpenApi(
        match calimero_app_abi::openapi::document(&abi, &info) {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        }
    ))))
}

/// One day of an app's usage book on the wire: every figure a decimal string.
/// `wallMs` is for information only; the quota counts fuel.
fn usage_day(day: u64, u: &crate::component::DayUsage) -> UsageDay {
    UsageDay {
        date: crate::component::utc_date(day),
        runs: u.runs.to_string(),
        fuel: u.fuel.to_string(),
        wall_ms: u.wall_ms.to_string(),
        writes: u.writes.to_string(),
        bytes_written: u.bytes_written.to_string(),
        events: u.events.to_string(),
        call_units: (u.call_units > 0).then(|| u.call_units.to_string()),
    }
}

/// What an app's runs used, for its owner and the admins of its organization
/// only: `today` and `days`, the last 30 days before it (oldest first), each UTC on
/// the node's app time; a day nothing ran is zeros, and so is every day of an app
/// recorded before components (SDK 0.12, no longer run).
async fn app_usage(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    managed(
        &node,
        &headers,
        &app,
        "only the app's owner or an org admin reads its usage",
    )
    .await?;
    let book = node.app_usage(&app).await?;
    let today = crate::component::utc_day(node.app_clock().now_ms());
    let day = |d: u64| usage_day(d, &book.on(d));
    let first = today.saturating_sub(crate::component::USAGE_DAYS - 1);
    Ok(Json(json!(AppUsage {
        today: day(today),
        days: (first..today).map(day).collect(),
    })))
}

/// The outbound requests the instance's runs made, newest first, for its
/// owner and the admins of its organization only: when, the method, host and path
/// (no query), the status or why it failed, the secret names asked for, and the
/// sizes; never a value, a body, a query string or a header. Each replica keeps
/// what its own runs sent, in memory ([`calimero_outbound::OutboundAudit`]).
async fn app_outbound_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    managed(
        &node,
        &headers,
        &app,
        "only the app's owner or an org admin reads its outbound log",
    )
    .await?;
    Ok(Json(
        serde_json::to_value(node.outbound_log(&app, after.as_deref(), limit).await)
            .unwrap_or_default(),
    ))
}

/// This area's routes, merged into [`super::router`].
/// The methods of `target` that the release `source` runs lists for its package in its
/// signed `uses` (`BundleUse::methods`): what a person is asked to let it call as them.
pub(crate) async fn delegable_methods(
    node: &Node,
    source: &crate::types::AppRecord,
    target: &crate::types::AppRecord,
) -> Result<Vec<String>, ApiError> {
    let (Some(from), Some(to)) = (node.release_of_app(source), node.release_of_app(target)) else {
        return Ok(Vec::new());
    };
    let card = crate::consent_page::release_capabilities(
        node,
        &from.at.package,
        &from.version,
        from.at.service.as_deref(),
    )
    .await?;
    let uses: BTreeMap<String, calimero_bundle::BundleUse> = match card.get("uses") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(uses) => serde_json::from_value(uses.clone())
            .map_err(|_| ApiError::internal("the release's uses are not readable"))?,
    };
    let mut methods: Vec<String> = uses
        .into_values()
        .filter(|u| u.package == to.at.package)
        .flat_map(|u| u.methods)
        .collect();
    methods.sort();
    methods.dedup();
    Ok(methods)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DelegateBody {
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// What a grant of `source` over `target` would be for `account`: both apps, and the methods
/// of `target` that the release `source` runs lists for its package. `404` unless the account
/// reaches both and they are two apps of one organization; `409 NOTHING_TO_DELEGATE` when the
/// release lists none. The route and the consent page's `delegate` request share it.
pub(crate) async fn delegation_plan(
    node: &Node,
    account: &str,
    source_id: &str,
    target_id: &str,
) -> Result<
    (
        crate::types::AppRecord,
        crate::types::AppRecord,
        Vec<String>,
    ),
    ApiError,
> {
    let source = node.app_caught_up(source_id, None).await?;
    let target = node.app(target_id).await?;
    let account = account.to_owned();
    // source and target share an org (checked below), so one lookup serves both.
    let org = node.org_of(&source.org);
    let reaches = node.sys(|s| {
        s.may_reach(&source, Some(&account), org.as_ref())
            && s.may_reach(&target, Some(&account), org.as_ref())
    });
    if !reaches || source_id == target_id || source.org != target.org {
        return Err(ApiError::new(
            404,
            "NOT_FOUND",
            "no such pair of apps of one organization that you reach",
        ));
    }
    let methods = delegable_methods(node, &source, &target).await?;
    if methods.is_empty() {
        return Err(ApiError::new(
            409,
            "NOTHING_TO_DELEGATE",
            &format!("the release {source_id} runs lists no method of {target_id}'s package to call as you"),
        ));
    }
    Ok((source, target, methods))
}

/// Let `source`'s runs for the caller call `target` as them (`SystemCmd::SetDelegation`):
/// the methods the release `source` runs lists for `target`'s package in its `uses`, with
/// the caller's passkey over exactly those (412 first). The caller must reach both apps,
/// which are in one organization. From then on `target` sees the caller, not `source`, as
/// the caller of those methods when `source` calls them for this person, and reads
/// `env::via()` to know it came through `source`. `409 NOTHING_TO_DELEGATE` when the release
/// lists none. The account holder's own: an app's frontend asks for it on the consent page
/// (`delegate`), never here, as for any approval.
async fn app_delegate(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((source_id, target_id)): Path<(String, String)>,
    Json(body): Json<DelegateBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let source_id = node.canonical_app_id(&source_id);
    let target_id = node.canonical_app_id(&target_id);
    delegate(&node, &p, &source_id, &target_id, body.confirm).await
}

/// The grant itself, for the route and the consent page alike.
pub(crate) async fn delegate(
    node: &Node,
    p: &Principal,
    source_id: &str,
    target_id: &str,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let account = p.account()?;
    let (_, _, methods) = delegation_plan(node, &account, source_id, target_id).await?;
    let args = crate::system::delegation_args(target_id, &methods);
    let consent = consent(node, p, source_id, "__delegate", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::SetDelegation {
            account,
            source: source_id.to_owned(),
            target: target_id.to_owned(),
            methods: Some(methods.clone()),
            consent,
        })
        .await?;
    Ok(Json(json!(DelegationMade {
        source: source_id.to_owned(),
        target: target_id.to_owned(),
        methods,
    })))
}

/// Take back what the caller let `source` do on `target` as them: no passkey, as it only
/// narrows. `404` when they granted nothing there.
async fn app_undelegate(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((source_id, target_id)): Path<(String, String)>,
) -> ApiResult {
    let source_id = node.canonical_app_id(&source_id);
    let target_id = node.canonical_app_id(&target_id);
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    p.settings_write()?;
    let account = p.account()?;
    if let Some(source) = node.sys(|s| s.apps.records.get(&source_id).cloned()) {
        p.in_scope(&node, &source)?;
    }
    let granted = node.sys(|s| {
        s.apps
            .delegations
            .get(&account)
            .and_then(|g| g.get(&source_id))
            .is_some_and(|t| t.contains_key(&target_id))
    });
    if !granted {
        return Err(ApiError::new(
            404,
            "NOT_DELEGATED",
            &format!("you let {source_id} do nothing on {target_id} as you"),
        ));
    }
    let _ok = node
        .sys_write(&SystemCmd::SetDelegation {
            account,
            source: source_id,
            target: target_id,
            methods: None,
            consent: Value::Null,
        })
        .await?;
    Ok(Json(json!({})))
}

/// What the caller lets `source` do as them: `{ source, items: [{ target, methods }], next }`.
async fn app_delegations(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(source_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    let source_id = node.canonical_app_id(&source_id);
    let p = signed_in(&node, &headers).await?;
    let account = p.account()?;
    let source = node.app_caught_up(&source_id, p.sys_index).await?;
    p.within(&node, &source)?;
    if !reaches(&node, &source, Some(&account), None) {
        return Err(ApiError::not_found("no such app"));
    }
    let granted = node.sys(|s| {
        s.apps
            .delegations
            .get(&account)
            .and_then(|g| g.get(&source_id))
            .cloned()
            .unwrap_or_default()
    });
    let (page, next) = crate::report::page_of(granted, after.as_deref(), limit, |(t, _)| t.clone());
    let items = page
        .into_iter()
        .map(|(target, methods)| DelegationRow { target, methods })
        .collect();
    Ok(Json(json!(Delegations {
        source: source_id,
        items,
        next,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SecretBody {
    value: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// The app, its release's declared secrets, and the account, for whoever manages the app.
async fn secrets_gate(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    holder_only: bool,
) -> Result<
    (
        Principal,
        crate::types::AppRecord,
        BTreeMap<String, calimero_bundle::BundleSecret>,
    ),
    ApiError,
> {
    let app_id = node.canonical_app_id(app_id);
    let p = if holder_only {
        holder(node, headers).await?
    } else {
        signed_in(node, headers).await?
    };
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    p.within(node, &app)?;
    if !manages_app(node, &app, p.caller.account()) {
        let refused = ApiError::forbidden(
            "only the app's owner, or whoever manages its organization's apps, handles its secrets",
        );
        return Err(hidden_from(node, &app, p.caller.account(), refused));
    }
    let declared = node
        .release_of_app(&app)
        .map(|r| r.version.secrets)
        .unwrap_or_default();
    Ok((p, app, declared))
}

/// The secrets the release an instance runs declares, and for each whether the instance
/// has its own value (`source: app`, with its fingerprint, who set it and when), its
/// deployment's (`deployment`), the cluster operator's granted one (`operator`) or a node's
/// (`cluster`). Never a value.
async fn app_secrets(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let (p, app, declared) = secrets_gate(&node, &headers, &app_id, false).await?;
    let own = node
        .view(&ViewRequest::new(
            app.app_id.clone(),
            crate::node::SECRETS_VIEW.to_owned(),
            Value::Null,
            p.caller,
        ))
        .await?
        .result;
    // The names its deployment, or the operator through a grant, holds a value of: the
    // instance's owner learns only that one is set there, never its fingerprint nor who set it.
    let package = node.release_of_app(&app).map(|r| r.at.package);
    let (from_deployment, from_operator, managed) = node.sys(|s| {
        let Some(p) = package.as_deref() else {
            return Default::default();
        };
        let deployment: BTreeSet<String> = s
            .deployment_secrets_of(&app.app_id, p)
            .map(|h| h.keys().cloned().collect())
            .unwrap_or_default();
        let Some(signer) = s.signer_of(p) else {
            return (deployment, BTreeSet::new(), BTreeSet::new());
        };
        let operator: BTreeSet<String> = s
            .operator_secrets_for(&app.app_id, (p, signer), &declared)
            .map(|(name, _)| name.clone())
            .collect();
        let managed: BTreeSet<String> = (declared.keys())
            .filter(|name| s.operator_covers(name, (p, signer)))
            .cloned()
            .collect();
        (deployment, operator, managed)
    });
    let secrets: BTreeMap<String, SecretView> = declared
        .into_iter()
        .map(|(name, d)| {
            let mut row = SecretView {
                host: d.host.clone(),
                paths: d.paths.clone(),
                binding: d.describe(&name),
                description: d.description.clone(),
                required: d.required,
                source: "cluster".to_owned(),
                header: d.header.clone(),
                format: d.format.clone(),
                body_field: d.body_field.clone(),
                fingerprint: None,
                set_by: None,
                set_at: None,
                managed: managed.contains(&name),
            };
            if row.managed {
                if from_operator.contains(&name) {
                    "operator".clone_into(&mut row.source);
                }
            } else if let Some(o) = own.get(&name).filter(|o| o.is_object()) {
                "app".clone_into(&mut row.source);
                row.fingerprint = o["fingerprint"].as_str().map(str::to_owned);
                row.set_by = o["setBy"].as_str().map(str::to_owned);
                row.set_at = o["setAt"].as_u64();
            } else if from_deployment.contains(&name) {
                "deployment".clone_into(&mut row.source);
            } else if from_operator.contains(&name) {
                "operator".clone_into(&mut row.source);
            }
            (name, row)
        })
        .collect();
    Ok(Json(json!(AppSecrets { secrets })))
}

/// Whether the operator's secret `name` covers the release `app` runs
/// ([`crate::system::SystemState::operator_covers`]).
fn operator_covers(node: &Node, app: &crate::types::AppRecord, name: &str) -> bool {
    let Some(package) = node.release_of_app(app).map(|r| r.at.package) else {
        return false;
    };
    node.sys(|s| {
        s.signer_of(&package)
            .is_some_and(|signer| s.operator_covers(name, (&package, signer)))
    })
}

/// Set the instance's own value of a secret its release declares, attached only where
/// that secret's binding says and never shown again: the owner's (or whoever manages the
/// organization's apps), with a step-up over `{ name, fingerprint }` (never the value).
async fn app_secret_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, name)): Path<(String, String)>,
    Json(mut body): Json<SecretBody>,
) -> ApiResult {
    let (p, app, declared) = secrets_gate(&node, &headers, &app_id, true).await?;
    if !declared.contains_key(&name) {
        return Err(ApiError::not_found(
            "the release this app runs declares no such secret",
        ));
    }
    if operator_covers(&node, &app, &name) {
        return Err(ApiError::new(
            403,
            "SECRET_MANAGED",
            "the cluster operator's secret of this name covers the release this app runs: \
             no value of the instance's own is used",
        ));
    }
    let value = crate::component::SecretValue(body.value);
    if !value.fits() {
        return Err(bad_secret_value());
    }
    // An older node would not apply the command: its replicas would hold no value.
    node.require_upgraded_nodes().await?;
    let fingerprint = value.fingerprint();
    let account = p.account()?;
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        "__set_secret",
        &json!({ "name": name, "fingerprint": fingerprint }),
        body.confirm.take(),
    )
    .await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__secret_set",
                json!({
                    "name": name, "value": value.0, "fingerprint": fingerprint,
                    "by": format!("account:{account}"), "at": now_secs(),
                }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::conflict(a.error.as_str().unwrap_or("refused")));
    }
    Ok(Json(json!(SecretSet {
        name,
        fingerprint,
        index: a.index,
    })))
}

/// Remove the instance's own value of a secret: the operator's applies again. Same rules
/// as setting one; a step-up over `{ name }`.
async fn app_secret_clear(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, name)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let (p, app, _declared) = secrets_gate(&node, &headers, &app_id, true).await?;
    node.require_upgraded_nodes().await?;
    let confirm = body.and_then(|Json(b)| b.confirm);
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        "__clear_secret",
        &json!({ "name": name }),
        confirm,
    )
    .await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__secret_clear",
                json!({ "name": name }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::not_found(
            "this app holds no value of that secret",
        ));
    }
    Ok(Json(json!(SecretCleared {
        name,
        index: a.index,
    })))
}

/// The references of the release `app` runs (`uses` in its signed manifest), by name; none
/// for an app without a release.
pub(crate) async fn release_uses(
    node: &Node,
    app: &crate::types::AppRecord,
) -> Result<BTreeMap<String, calimero_bundle::BundleUse>, ApiError> {
    let Some(release) = node.release_of_app(app) else {
        return Ok(BTreeMap::new());
    };
    let card = crate::consent_page::release_capabilities(
        node,
        &release.at.package,
        &release.version,
        release.at.service.as_deref(),
    )
    .await?;
    Ok(serde_json::from_value(card["uses"].clone()).unwrap_or_default())
}

/// Whether `release` is of `u`'s package and inside its range.
pub(crate) fn in_range(
    u: &calimero_bundle::BundleUse,
    release: &crate::system::PackageRef,
) -> bool {
    release.package == u.package
        && semver::VersionReq::parse(&u.range).is_ok_and(|range| {
            semver::Version::parse(&release.version).is_ok_and(|v| range.matches(&v))
        })
}

/// One link of an instance as `GET /apps/{app}/links` answers it: the reference (`null`
/// fields for a link its release no longer names), the app linked under it, the release
/// that app runs and whether it is in the reference's range (`null` with nothing linked).
fn link_row(
    node: &Node,
    name: &str,
    u: Option<&calimero_bundle::BundleUse>,
    linked: Option<&str>,
) -> LinkRow {
    let release = linked
        .and_then(|id| node.sys(|s| s.apps.records.get(id).cloned()))
        .and_then(|a| node.release_of_app(&a))
        .map(|r| r.at);
    let fits = match (u, &release) {
        (Some(u), Some(r)) => Some(in_range(u, r)),
        _ => None,
    };
    LinkRow {
        name: name.to_owned(),
        package: u.map(|u| u.package.clone()),
        range: u.map(|u| u.range.clone()),
        mode: u.map(|u| u.mode),
        app: linked.map(str::to_owned),
        version: release.map(|r| r.version),
        in_range: fits,
    }
}

/// An instance's links (`GET /apps/{app}/links`): each reference of the release it runs,
/// with the app linked under it (a unit member made with it, or an app its owner attached),
/// that app's release and whether it is in range. Who reaches the app reads them.
async fn app_links(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let _p = gate(&node, &headers, &app, "*", false).await?;
    let uses = release_uses(&node, &app).await?;
    let linked = |name: &str| {
        app.links
            .get(name)
            .or_else(|| app.attached.get(name))
            .map(String::as_str)
    };
    let mut rows: Vec<LinkRow> = uses
        .iter()
        .map(|(name, u)| link_row(&node, name, Some(u), linked(name)))
        .collect();
    for name in app.links.keys().chain(app.attached.keys()) {
        if !uses.contains_key(name) {
            rows.push(link_row(&node, name, None, linked(name)));
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    let (items, next) = crate::report::page_of(rows, after.as_deref(), limit, |r| r.name.clone());
    Ok(Json(json!(AppLinkList {
        app: app_id,
        items,
        next,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct LinkBody {
    app: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UnlinkBody {
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Attach an app the caller runs to one of the instance's `attach` references
/// (`SystemCmd::LinkApp`): whoever manages both apps, in one organization, with a passkey
/// assertion (412 first). The app must run the reference's package; one outside its range is
/// attached, and the answer says so (`inRange: false`). Answers the link as `GET .../links`
/// lists it.
async fn app_link(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, name)): Path<(String, String)>,
    Json(body): Json<LinkBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let target_id = node.canonical_app_id(&body.app);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    let target = node.app(&target_id).await?;
    require_caught_up(!node.left_unseen(&target_id))?;
    if ![&app, &target]
        .iter()
        .all(|a| manages_app(&node, a, Some(&actor)))
    {
        let refused = ApiError::forbidden(crate::system::ONLY_MANAGERS_LINK);
        let refused = hidden_from(&node, &target, Some(&actor), refused);
        return Err(hidden_from(&node, &app, Some(&actor), refused));
    }
    if target_id == app_id || target.org != app.org {
        return Err(ApiError::bad_request(
            "NOT_ATTACHABLE",
            "only another app of the same organization is attached",
        ));
    }
    let uses = release_uses(&node, &app).await?;
    let Some(u) = uses
        .get(&name)
        .filter(|u| u.mode == calimero_bundle::UseMode::Attach)
    else {
        return Err(ApiError::new(
            409,
            "NOT_AN_ATTACH_REFERENCE",
            &format!("the release {app_id} runs names no `attach` reference {name}"),
        ));
    };
    let runs = node.release_of_app(&target).map(|r| r.at);
    if runs.as_ref().is_none_or(|r| r.package != u.package) {
        return Err(ApiError::new(
            409,
            "WRONG_PACKAGE",
            &format!(
                "{name} takes an app of {}: {target_id} runs another",
                u.package
            ),
        ));
    }
    // Before the passkey step-up: a node that could not apply it refuses it anyway.
    let args = crate::system::link_app_args(&name, Some(&target_id));
    let consent = consent(&node, &p, &app_id, "__link", &args, body.confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::LinkApp {
            app_id,
            name: name.clone(),
            target: Some(target_id.clone()),
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!(link_row(
        &node,
        &name,
        Some(u),
        Some(&target_id)
    ))))
}

/// Detach the app attached under `name` (`SystemCmd::LinkApp` with no target): whoever
/// manages the instance, with a passkey assertion (412 first). A unit member is never
/// detached. `404 NOT_ATTACHED` when nothing is attached there.
async fn app_unlink(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, name)): Path<(String, String)>,
    Json(body): Json<UnlinkBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    if !manages_app(&node, &app, Some(&actor)) {
        let refused = ApiError::forbidden(crate::system::ONLY_MANAGERS_LINK);
        return Err(hidden_from(&node, &app, Some(&actor), refused));
    }
    if !app.attached.contains_key(&name) {
        return Err(ApiError::new(
            404,
            "NOT_ATTACHED",
            &format!("no app is attached to {app_id} as {name}"),
        ));
    }
    let args = crate::system::link_app_args(&name, None);
    let consent = consent(&node, &p, &app_id, "__link", &args, body.confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::LinkApp {
            app_id,
            name,
            target: None,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

/// An instance's origin: never served, so no `served`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AddAppOriginBody {
    origin: String,
    #[serde(default)]
    rp_id: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Refuse unless `account` manages instance `app_id`, on fresh state: `404` for an
/// instance it does not reach, `403` for one it reaches.
async fn manages_instance(node: &Node, account: &str, app_id: &str) -> Result<(), ApiError> {
    let app = node.app_caught_up(app_id, None).await?;
    if manages_app(node, &app, Some(account)) {
        return Ok(());
    }
    node.sys_with_org(&app.org, |s, org| {
        if s.may_reach(&app, Some(account), org) {
            return Err(ApiError::forbidden(
                "only whoever manages the instance handles its origins: its owner or an admin of its organization",
            ));
        }
        Err(ApiError::not_found("no such app"))
    })
}

/// The origins registered for app instance `app`, for whoever manages it.
async fn app_origins(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<AppOriginList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let app = node.canonical_app_id(&app);
    let account = holder(&node, &headers).await?.account()?;
    manages_instance(&node, &account, &app).await?;
    let mut origins: Vec<crate::origins::OriginView> = node.sys(|s| {
        s.origins_of_app(&app)
            .map(|(origin, o)| crate::origins::origin_json(origin, o))
            .collect()
    });
    origins.sort_by(|a, b| a.origin.cmp(&b.origin));
    let (items, next) =
        crate::report::page_of(origins, after.as_deref(), limit, |o| o.origin.clone());
    Ok(Json(AppOriginList { app, items, next }))
}

/// `GET /apps/{app}/origins`: the origins registered for an instance.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppOriginList {
    app: String,
    items: Vec<crate::origins::OriginView>,
    next: Option<String>,
}

/// Register an origin for app instance `app`, with a manager's passkey assertion over
/// `{app} / __add_origin / { origin, rpId }` (the rp-id as the node resolves it): the
/// sessions opened there reach that instance alone.
async fn app_origin_add(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Json(body): Json<AddAppOriginBody>,
) -> ApiResult {
    let app = node.canonical_app_id(&app);
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let origin = body.origin;
    let rp_id = super::origins::registrable(&node, &origin, body.rp_id.as_deref())?;
    manages_instance(&node, &account, &app).await?;
    let org = node
        .sys(|s| s.apps.records.get(&app).map(|r| r.org.clone()))
        .ok_or_else(|| ApiError::not_found("no such app"))?;
    let new = node.sys(|s| {
        match s.packages.package_origins.get(&origin) {
            Some(o) if o.app.as_deref() != Some(app.as_str()) => {
                return Err(super::origins::taken(
                    "another package or app registered that origin",
                ))
            }
            Some(_) => return Ok(false),
            None => {}
        }
        if s.origins_of_app(&app).count() >= crate::origins::MAX_ORIGINS_PER_APP {
            return Err(ApiError::new(
                429,
                "QUOTA_EXCEEDED",
                &format!(
                    "an instance registers at most {} origins",
                    crate::origins::MAX_ORIGINS_PER_APP
                ),
            ));
        }
        if s.apps
            .records
            .get(&app)
            .is_some_and(|r| s.org_origins_full(&r.org))
        {
            return Err(ApiError::new(
                429,
                "QUOTA_EXCEEDED",
                &format!(
                    "an organization's instances register at most {} origins",
                    crate::origins::MAX_APP_ORIGINS_PER_ORG
                ),
            ));
        }
        if s.origins_full(true) {
            return Err(ApiError::new(
                429,
                "QUOTA_EXCEEDED",
                "this cluster holds as many origins as it takes",
            ));
        }
        Ok(true)
    })?;
    if new {
        super::origins::proven(&node, &origin, &format!("org:{org}")).await?;
    }
    // Before the passkey step-up, as a `503` here must not use the approval up.
    let record = node.app(&app).await?;
    let teams = record.access.teams();
    let standing = node.carried_standing(&record.org, &account, &teams).await?;
    let consent = consent(
        &node,
        &p,
        &app,
        "__add_origin",
        &crate::origins::add_args(&origin, &rp_id, false),
        body.confirm,
    )
    .await?;
    let out = node
        .sys_write(&SystemCmd::AddAppOrigin {
            app_id: app.clone(),
            origin: origin.clone(),
            rp_id: rp_id.clone(),
            registration: crate::origins::new_registration(),
            actor: account.clone(),
            at: command_time(&node),
            consent,
            standing,
        })
        .await?;
    info!(%app, %origin, %rp_id, "registered an origin for an instance");
    tracing::debug!(%app, %origin, %account, "the origin's registrant");
    Ok(Json(out))
}

/// Remove an origin of app instance `app`, with a manager's passkey assertion over
/// `{app} / __remove_origin / { origin }`. The sessions opened on it are refused from then on.
async fn app_origin_remove(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Json(body): Json<super::origins::RemoveOriginBody>,
) -> ApiResult {
    let app = node.canonical_app_id(&app);
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    manages_instance(&node, &account, &app).await?;
    let origin = body.origin;
    let held = node.sys(|s| {
        s.packages
            .package_origins
            .get(&origin)
            .is_some_and(|o| o.app.as_deref() == Some(app.as_str()))
    });
    if !held {
        return Err(ApiError::not_found(
            "that origin is not registered for this app",
        ));
    }
    let record = node.app(&app).await?;
    let teams = record.access.teams();
    let standing = node.carried_standing(&record.org, &account, &teams).await?;
    let consent = consent(
        &node,
        &p,
        &app,
        "__remove_origin",
        &json!({ "origin": origin }),
        body.confirm,
    )
    .await?;
    let out = node
        .sys_write(&SystemCmd::RemoveAppOrigin {
            app_id: app.clone(),
            origin: origin.clone(),
            actor: account.clone(),
            consent,
            standing,
        })
        .await?;
    info!(%app, %origin, "removed an origin of an instance");
    tracing::debug!(%app, %origin, %account, "the origin's remover");
    Ok(Json(out))
}

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps", post(app_create).get(app_list))
        .route("/apps/{app}", get(app_get).delete(app_delete))
        .route("/apps/{app}/metadata", post(app_metadata))
        .route("/apps/{app}/storage", get(app_storage))
        .route("/apps/{app}/usage", get(app_usage))
        .route("/apps/{app}/outbound-log", get(app_outbound_log))
        .route("/apps/{app}/abi", get(app_abi))
        .route("/apps/{app}/openapi.json", get(app_openapi))
        .route("/apps/{app}/attestation", get(app_attestation))
        .route("/apps/{app}/access", post(app_access))
        .route(
            "/apps/{app}/origins",
            get(app_origins)
                .post(app_origin_add)
                .delete(app_origin_remove),
        )
        .route(
            "/apps/{app}/invites",
            post(app_invite_create).get(app_invite_list),
        )
        .route("/apps/{app}/invites/{key}", delete(app_invite_revoke))
        .route("/apps/{app}/transfer", post(app_transfer))
        .route("/apps/{app}/move", post(app_move))
        .route("/apps/{app}/delegations", get(app_delegations))
        .route(
            "/apps/{app}/delegations/{target}",
            put(app_delegate).delete(app_undelegate),
        )
        .route("/apps/{app}/links", get(app_links))
        .route("/apps/{app}/links/{name}", put(app_link).delete(app_unlink))
        .route("/apps/{app}/xcalls", get(app_xcalls))
        .route("/apps/{app}/secrets", get(app_secrets))
        .route(
            "/apps/{app}/secrets/{name}",
            put(app_secret_set).delete(app_secret_clear),
        )
}

/// `GET /apps/{app}/attestation`: the app, the cluster each replica's quote must bind, and
/// each replica's receipt-key attestation (or why it could not be fetched).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppAttestations {
    app_id: String,
    cluster: String,
    replicas: Vec<ReplicaAttestation>,
}

/// One replica's receipt-key attestation, or the error fetching it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum ReplicaAttestation {
    /// The replica's attestation document.
    Attested { node: u64, attestation: Value },
    /// Why the replica's document could not be fetched.
    Unreachable { node: u64, error: String },
}

/// What `POST /apps` answers: the new instance, its app group and replicas,
/// whether its release ships a compute component, and the apps it created with it by name.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppCreated {
    app_id: String,
    group: u64,
    replicas: Vec<u64>,
    compute: bool,
    links: BTreeMap<String, String>,
}

/// `GET /apps`: the instances the caller reaches.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppList {
    items: Vec<AppEntry>,
    next: Option<String>,
}

/// An instance as `GET /apps` lists it: the release it runs (`null` for none known) and the
/// deployment it came from.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppEntry {
    app_id: String,
    name: String,
    owner: String,
    org: String,
    bundle: String,
    package: Option<String>,
    version: Option<String>,
    deployment: Option<String>,
}

/// What `DELETE /apps/{app}` answers: the app, and the members of its unit that went with it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppDeleted {
    app_id: String,
    deleted: bool,
    members: Vec<String>,
}

/// What `POST /apps/{app}/invites` answers: the invite's token, shown once.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppInviteMade {
    token: String,
}

/// `GET /apps/{app}/invites`: the instance's invites.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppInviteList {
    items: Vec<AppInviteView>,
    next: Option<String>,
}

/// An instance invite: its key, uses left, expiry, maker and the grant scope it carries.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppInviteView {
    invite_key: String,
    uses_left: u32,
    expires_at: u64,
    expired: bool,
    created_by: String,
    created_at: u64,
    scope: Option<Value>,
}

/// `GET /apps/{app}/storage`: keys, bytes, the bytes of its files, and when it last committed a
/// write (Unix seconds; `null` before its first).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppStorage {
    keys: u64,
    bytes: u64,
    blob_bytes: u64,
    last_write_at: Option<u64>,
}

/// `GET /apps/{app}/abi`: the bundle the app group runs and the ABI it embeds (`null`: none).
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppAbi {
    bundle: String,
    abi: Option<Value>,
}

/// `GET /apps/{app}/openapi.json`: the app's OpenAPI document, generated from its ABI.
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct AppOpenApi(serde_json::Map<String, Value>);

/// One day of an app's usage book: every figure a decimal string; `wallMs` is for
/// information only.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UsageDay {
    date: String,
    runs: String,
    fuel: String,
    wall_ms: String,
    writes: String,
    bytes_written: String,
    events: String,
    /// Left out while there are none, as a node before them leaves it.
    #[serde(skip_serializing_if = "Option::is_none")]
    call_units: Option<String>,
}

/// `GET /apps/{app}/usage`: today, and the 30 days before it, oldest first.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppUsage {
    today: UsageDay,
    days: Vec<UsageDay>,
}

/// What `PUT /apps/{app}/delegations/{target}` answers: the methods the caller let `source`
/// call on `target` as them.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DelegationMade {
    source: String,
    target: String,
    methods: Vec<String>,
}

/// `GET /apps/{app}/delegations`: what the caller lets `source` do as them, by target.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Delegations {
    source: String,
    items: Vec<DelegationRow>,
    next: Option<String>,
}

/// One target of [`Delegations`] and the methods the caller let the source call on it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DelegationRow {
    target: String,
    methods: Vec<String>,
}

/// `GET /apps/{app}/secrets`: each secret the release declares, by name.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppSecrets {
    secrets: BTreeMap<String, SecretView>,
}

/// A declared secret: where it goes, and whose value it takes (`app`: the instance's own,
/// with its fingerprint; `deployment`; `operator`; `cluster`: the node's), and whether the
/// operator's secret covers its release, so no own or deployment value of it is used.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SecretView {
    host: String,
    paths: Vec<String>,
    binding: String,
    description: String,
    required: bool,
    source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    set_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    set_at: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    managed: bool,
}

/// What `PUT /apps/{app}/secrets/{name}` answers: the value's fingerprint and the app log's entry.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SecretSet {
    name: String,
    fingerprint: String,
    index: u64,
}

/// What `DELETE /apps/{app}/secrets/{name}` answers: the app log's entry.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SecretCleared {
    name: String,
    index: u64,
}

/// `GET /apps/{app}/links`: each reference of the release the instance runs and what is linked.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppLinkList {
    app: String,
    items: Vec<LinkRow>,
    next: Option<String>,
}

/// One link of an instance: the reference (`null` fields for one its release no longer names),
/// the app linked, its release and whether it is in the reference's range (`null`: nothing linked).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LinkRow {
    name: String,
    package: Option<String>,
    range: Option<String>,
    mode: Option<calimero_bundle::UseMode>,
    app: Option<String>,
    version: Option<String>,
    in_range: Option<bool>,
}

#[cfg(test)]
mod held_place_tests {
    use super::*;

    /// A place is given back while nothing is proposed, and once proposed only for a refusal:
    /// a request dropped mid-proposal, or answered with an outcome still open, keeps it.
    #[test]
    fn a_proposed_instance_keeps_its_place_unless_refused() {
        let fate = |steps: &dyn Fn(&mut PlaceFate)| {
            let mut f = PlaceFate::default();
            steps(&mut f);
            f.given_back()
        };
        let answered = |e: Option<ApiError>| {
            move |f: &mut PlaceFate| {
                f.proposed();
                f.answered(&e.clone().map_or(Ok(()), Err));
            }
        };
        assert!(fate(&|_| {}));
        assert!(!fate(&PlaceFate::proposed));
        assert!(!fate(&answered(None)));
        assert!(fate(&answered(Some(ApiError::conflict("app exists")))));
        assert!(!fate(&answered(Some(ApiError::unavailable("no leader")))));
        assert!(!fate(&answered(Some(ApiError::new(
            408,
            "TIMEOUT",
            "timed out"
        )))));
    }

    /// A refused install gives its place back; one whose entry may yet be logged keeps it.
    #[test]
    fn only_an_install_refused_outright_gives_its_place_back() {
        assert!(refused_outright(&ApiError::conflict("app exists")));
        assert!(refused_outright(&ApiError::bad_request(
            "BAD_REQUEST",
            "no"
        )));
        assert!(!refused_outright(&ApiError::unavailable("no leader")));
        assert!(!refused_outright(&ApiError::internal("lost")));
        assert!(!refused_outright(&ApiError::new(
            504,
            "TIMEOUT",
            "timed out"
        )));
        assert!(!refused_outright(&ApiError::new(
            408,
            "TIMEOUT",
            "timed out"
        )));
    }
}
