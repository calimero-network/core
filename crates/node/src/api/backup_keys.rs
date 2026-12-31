//! The API's routes for backup keys: the X25519 public keys the recovery disk
//! seals each app's backups to (`crate::recovery_disk`). Whoever upgrades an
//! app holds the key ([`crate::system::SystemState::backup_holder`]): the
//! operator, with its signature (`/ops/backup-key`), where it upgrades apps;
//! else an organization's org-wide `MANAGE_PACKAGE` holders
//! (`/orgs/{org}/backup-key`), with a passkey. Every app is in an organization, so no
//! account holds a key of its own. The private half never reaches
//! a node: a node only seals to it.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers read `api.rs`'s items, as every area does"
)]
use super::*;
use crate::system::{backup_key_fits, BackupHolder, BAD_BACKUP_KEY, NOT_BACKUP_HOLDER, OPERATOR};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BackupKeyBody {
    /// The X25519 public key, 64 lowercase hex.
    public_key: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OpsBackupKeyBody {
    /// The X25519 public key, 64 lowercase hex.
    public_key: String,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

fn checked(public_key: &str) -> Result<(), ApiError> {
    if backup_key_fits(public_key) {
        Ok(())
    } else {
        Err(ApiError::bad_request("BAD_BACKUP_KEY", BAD_BACKUP_KEY))
    }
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
        key: s
            .recovery
            .backup_keys
            .get(&holder.key())
            .map(|k| BackupKeyView {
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
    standing: Option<Box<crate::types::Org>>,
) -> ApiResult<Json<BackupKeyAnswer>> {
    let _ok = node
        .sys_write(&SystemCmd::SetBackupKey {
            holder: holder.clone(),
            public_key,
            actor,
            at: command_time(node),
            proof,
            standing,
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
    checked(&b.public_key)?;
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
        None,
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
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    if node
        .sys_with_org(&org, |_, o| o.and_then(|o| o.role(&actor)))
        .is_none()
    {
        return Err(ApiError::not_found("no such organization"));
    }
    Ok(answer(&node, &BackupHolder::Org(org)))
}

/// Set an organization's backup key: those who upgrade all its apps (its
/// org-wide `MANAGE_PACKAGE` holders), with a passkey over `org:<org> /
/// __set_backup_key / { publicKey }` (`412` first).
async fn org_set_backup_key(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(b): Json<BackupKeyBody>,
) -> ApiResult<Json<BackupKeyAnswer>> {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    owner_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    let holder = BackupHolder::Org(org.clone());
    if !node.sys_with_org(&org, |s, o| s.may_set_backup_key(&holder, &actor, o)) {
        return Err(ApiError::forbidden(NOT_BACKUP_HOLDER));
    }
    checked(&b.public_key)?;
    let args = json!({ "publicKey": b.public_key });
    // Before the passkey step-up: a `503` here must not use the approval up.
    let standing = node.carried_standing(&org, &actor, &[]).await?;
    let proof = org_consent(&node, &p, &org, "__set_backup_key", &args, b.confirm).await?;
    set(&node, holder, b.public_key, actor, proof, standing).await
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
}
