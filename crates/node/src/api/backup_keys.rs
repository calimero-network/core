//! The API's routes for backup keys: the X25519 or X-Wing public keys the
//! recovery disk seals each app's backups to (`crate::recovery_disk`; an
//! X-Wing key from [`Feature::HybridBackupKeys`]). Whoever upgrades an
//! app holds the key ([`crate::system::SystemState::backup_holder`]): the
//! operator, with its signature (`/ops/backup-key`), where it upgrades apps;
//! else an organization's org-wide `MANAGE_APPLICATION` holders
//! (`/orgs/{org}/backup-key`) and an account for its personal apps
//! (`/auth/backup-key`), each with a passkey. The private half never reaches
//! a node: a node only seals to it.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers read `api.rs`'s items, as every area does"
)]
use super::*;
use crate::system::cluster_version::Feature;
use crate::system::{
    backup_key_fits, BackupHolder, BAD_BACKUP_KEY, HYBRID_BACKUP_KEY_HEX_LEN, NOT_BACKUP_HOLDER,
    OPERATOR,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BackupKeyBody {
    /// The X25519 (64) or X-Wing (2432) public key, lowercase hex.
    public_key: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OpsBackupKeyBody {
    /// The X25519 (64) or X-Wing (2432) public key, lowercase hex.
    public_key: String,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// A key well formed (its length first, bounded by [`HYBRID_BACKUP_KEY_HEX_LEN`], then an
/// X-Wing key decoded), and the features setting it needs on this cluster: `409
/// FEATURE_NOT_ACTIVE` for an X-Wing key below [`Feature::HybridBackupKeys`]. A
/// post-quantum-only node refuses an X25519 key `400 POST_QUANTUM_REQUIRED`
/// ([Post-quantum only](https://calimero-network.github.io/core/operate/deployment/#post-quantum-only)).
async fn checked(node: &Node, public_key: &str) -> Result<(), ApiError> {
    let bad = || ApiError::bad_request("BAD_BACKUP_KEY", BAD_BACKUP_KEY);
    if !backup_key_fits(public_key, true) {
        return Err(bad());
    }
    if node.config.post_quantum_only && public_key.len() != HYBRID_BACKUP_KEY_HEX_LEN {
        return Err(crate::node::post_quantum_required(
            "a backup key is an X-Wing public key (2432 hex), not an X25519 one",
        ));
    }
    let mut features = vec![Feature::BackupKeys];
    if public_key.len() == HYBRID_BACKUP_KEY_HEX_LEN {
        let _key = calimero_client::recovery::Recipient::from_hex(public_key).map_err(|_| bad())?;
        features.push(Feature::HybridBackupKeys);
    }
    node.require_features(&features).await
}

/// A holder's backup key as the API answers it (`#BackupKeyAnswer`): `apps` is how many
/// apps' backups open with it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct BackupKeyAnswer {
    holder: BackupHolder,
    key: Option<BackupKeyView>,
    apps: usize,
}

/// The key itself, `null` while none is set.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BackupKeyView {
    public_key: String,
    set_at: u64,
    set_by: String,
}

fn answer(node: &Node, holder: &BackupHolder) -> Json<BackupKeyAnswer> {
    Json(node.sys(|s| backup_key_answer(s, holder)))
}

/// [`answer`] on the state `s`.
pub(super) fn backup_key_answer(s: &SystemState, holder: &BackupHolder) -> BackupKeyAnswer {
    BackupKeyAnswer {
        holder: holder.clone(),
        key: s.backup_keys.get(&holder.key()).map(|k| BackupKeyView {
            public_key: k.public_key.clone(),
            set_at: k.set_at,
            set_by: k.set_by.clone(),
        }),
        apps: s.apps_of_holder(holder).count(),
    }
}

/// Write `holder`'s key, its proof already made.
async fn set(
    node: &Node,
    holder: BackupHolder,
    public_key: String,
    actor: String,
    proof: Value,
) -> ApiResult<Json<BackupKeyAnswer>> {
    let _ok = node
        .sys_write(&SystemCmd::SetBackupKey {
            holder: holder.clone(),
            public_key,
            actor,
            at: recovery_now(node),
            proof,
        })
        .await?;
    Ok(answer(node, &holder))
}

/// The operator's backup key, where it upgrades apps.
async fn ops_backup_key(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<BackupKeyAnswer>> {
    operator(&node, &headers)?;
    Ok(answer(&node, &BackupHolder::Operator))
}

/// Set the operator's backup key: signed over `operator / __set_backup_key /
/// { publicKey }`, where the operator upgrades apps.
async fn ops_set_backup_key(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<OpsBackupKeyBody>,
) -> ApiResult<Json<BackupKeyAnswer>> {
    operator(&node, &headers)?;
    operator_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    checked(&node, &b.public_key).await?;
    let proof = operator_proof(
        &node,
        OPERATOR,
        "__set_backup_key",
        &json!({ "publicKey": b.public_key }),
        b.operator_proof,
    )?;
    set(
        &node,
        BackupHolder::Operator,
        b.public_key,
        OPERATOR.to_owned(),
        proof,
    )
    .await
}

/// An organization's backup key: any member reads it.
async fn org_backup_key(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<BackupKeyAnswer>> {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    if node
        .sys_with_org(&org, |_, o| o.and_then(|o| o.role(&actor)))
        .is_none()
    {
        return Err(ApiError::not_found("no such organization"));
    }
    Ok(answer(&node, &BackupHolder::Org(org)))
}

/// Set an organization's backup key: those who upgrade all its apps (its
/// org-wide `MANAGE_APPLICATION` holders), with a passkey over `org:<org> /
/// __set_backup_key / { publicKey }` (`412` first).
async fn org_set_backup_key(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(b): Json<BackupKeyBody>,
) -> ApiResult<Json<BackupKeyAnswer>> {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    owner_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    let holder = BackupHolder::Org(org.clone());
    if !node.sys(|s| s.may_set_backup_key(&holder, &actor)) {
        return Err(ApiError::forbidden(NOT_BACKUP_HOLDER));
    }
    checked(&node, &b.public_key).await?;
    let args = json!({ "publicKey": b.public_key });
    let proof = org_consent(&node, &p, &org, "__set_backup_key", &args, b.confirm).await?;
    set(&node, holder, b.public_key, actor, proof).await
}

/// The signed-in account's backup key, for its personal apps.
async fn account_backup_key(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<BackupKeyAnswer>> {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    Ok(answer(&node, &BackupHolder::Account(actor)))
}

/// Set the account's backup key, with its passkey over `account:<a> /
/// __set_backup_key / { publicKey }` (`412` first).
async fn account_set_backup_key(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<BackupKeyBody>,
) -> ApiResult<Json<BackupKeyAnswer>> {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    owner_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    checked(&node, &b.public_key).await?;
    let args = json!({ "publicKey": b.public_key });
    let proof = consent(
        &node,
        &p,
        &format!("account:{actor}"),
        "__set_backup_key",
        &args,
        b.confirm,
    )
    .await?;
    set(
        &node,
        BackupHolder::Account(actor.clone()),
        b.public_key,
        actor,
        proof,
    )
    .await
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route(
            "/ops/backup-key",
            get(ops_backup_key).post(ops_set_backup_key),
        )
        .route(
            "/orgs/{org}/backup-key",
            get(org_backup_key).post(org_set_backup_key),
        )
        .route(
            "/auth/backup-key",
            get(account_backup_key).post(account_set_backup_key),
        )
}
