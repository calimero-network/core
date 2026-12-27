//! The websites that may frame an instance's pages (`/apps/{app}/embed-sites`): its owner's or
//! an admin's list, the instance's half of framing beside the release's marked pages and the
//! organization's `allowEmbedding`; `app_host` reads it when it serves a marked page on the
//! instance route
//! ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).

use std::sync::Arc;

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers read `api.rs`'s items, as every area does"
)]
use super::*;
use crate::system::cluster_version::Feature;
use crate::system::{embed_sites_args, embed_sites_refusal};
use crate::types::AppRecord;

/// What `PUT /apps/{app}/embed-sites` takes.
#[derive(Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct EmbedSitesBody {
    /// The whole list, replacing the one before; empty: no website frames the instance.
    sites: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    confirm: Option<ConfirmBody>,
}

/// What `GET` and `PUT /apps/{app}/embed-sites` answer.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EmbedSites {
    /// The websites named, in the order given.
    sites: Vec<String>,
    /// Whether the instance's organization allows embedding: off, no website frames it,
    /// whatever `sites` names.
    allow_embedding: bool,
}

/// The instance `app_id`, when `account` manages it (its owner, or an admin of its
/// organization), judged on fresh state: `404` for one it does not reach, `403` for one it
/// reaches.
async fn managed(node: &Node, account: &str, app_id: &str) -> Result<AppRecord, ApiError> {
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(app_id).await?;
    let org = node.org_of(&app.org);
    let manages = node.sys(|s| {
        fresh_record(s, &app).is_some_and(|app| s.manages_app(app, account, org.as_ref()))
    });
    if !manages {
        let refused = ApiError::forbidden(
            "only the instance's owner or an admin of its organization names the websites that may frame its pages",
        );
        return Err(apps::hidden_from(node, &app, Some(account), refused));
    }
    Ok(app)
}

/// The answer for `app`, its sites as `sites`.
fn answer(node: &Node, app: &AppRecord, sites: Vec<String>) -> Json<EmbedSites> {
    let allow_embedding = node.org_of(&app.org).is_some_and(|o| o.allow_embedding);
    Json(EmbedSites {
        sites,
        allow_embedding,
    })
}

/// The websites that may frame the instance's marked pages, for whoever manages it.
async fn embed_sites_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<EmbedSites>> {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    let app = managed(&node, &actor, &app_id).await?;
    let sites = app.embed_sites.clone();
    Ok(answer(&node, &app, sites))
}

/// Name the websites that may frame the instance's marked pages (`SystemCmd::SetEmbedSites`):
/// whoever manages it, with a passkey over the whole list (`412` first), once the cluster
/// version brings `embedSites`. The list is judged before the passkey is asked for.
async fn embed_sites_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<EmbedSitesBody>,
) -> ApiResult<Json<EmbedSites>> {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    let app = managed(&node, &actor, &app_id).await?;
    if let Some(refused) = embed_sites_refusal(&body.sites) {
        return Err(ApiError::bad_request(refused.code(), &refused.message()));
    }
    // Before the passkey step-up: a node that could not apply it refuses it anyway.
    node.require_features(&[Feature::EmbedSites]).await?;
    let args = embed_sites_args(&body.sites);
    let consent = consent(&node, &p, &app_id, "__set_embed_sites", &args, body.confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::SetEmbedSites {
            app_id,
            sites: body.sites.clone(),
            actor,
            consent,
        })
        .await?;
    Ok(answer(&node, &app, body.sites))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new().route(
        "/apps/{app}/embed-sites",
        get(embed_sites_get).put(embed_sites_set),
    )
}
