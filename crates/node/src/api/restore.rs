//! `POST /ops/apps/{app}/restore`: restore an app from its sealed backup, as
//! the operator's signed decision (`<app> / __restore_app / { backup, sha256 }`).
//!
//! The node that receives it must hold the backup in its `--backup-dir`
//! (`{backup-dir}/{app}/{name}` with its manifest beside it, `crate::backup`)
//! and becomes the restore's seed (`crate::node::restore`). Everything that
//! can be judged before the operator signs is judged first: the backup is
//! found, opens under this cluster's key for this app, its format and release
//! are ones this node reads, and the bundle its state runs is installed.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{operator, operator_proof, settle_app_statements, ApiResult, OperatorProofBody};
use crate::backup::BackupError;
use crate::error::ApiError;
use crate::node::present_secrets::SeedSecrets;
use crate::node::restore::{backup_code, AppRestored};
use crate::node::{off_workers, Node};
use crate::system::cluster_version::Feature;
use crate::system::SystemCmd;
use crate::types::{AppRecord, PendingRestore, RestoreSource};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RestoreBody {
    /// The backup's file name in `{backup-dir}/{app}/`; the newest when absent.
    #[serde(default)]
    backup: Option<String>,
    /// Restore from a recovery-disk file instead (`--recover-from`, else
    /// `--recovery-dir`), opened with its key.
    #[serde(default)]
    recovery: Option<RecoveryFileBody>,
    /// Restore with the backup's secret values, not the app's present ones.
    #[serde(default)]
    use_backup_secrets: bool,
    /// The name of a state built on this node instead (`POST /ops/apps/{app}/build`).
    #[serde(default)]
    built: Option<String>,
    /// Takes a state that nothing proves.
    #[serde(default)]
    unproven: bool,
    /// The app group it replaces: refused once the app is in another one.
    #[serde(default)]
    group: Option<u64>,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// A recovery-disk file in the operator's directory and the data key its
/// holder opened from it (hex): what proves the holder sent it.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoveryFileBody {
    file: String,
    key: String,
}

impl RecoveryFileBody {
    fn key(&self) -> Result<zeroize::Zeroizing<[u8; 32]>, ApiError> {
        let bytes = zeroize::Zeroizing::new(hex::decode(&self.key).unwrap_or_default());
        let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
            ApiError::bad_request("BAD_RECOVERY_KEY", "a file's key is 32 bytes of hex")
        })?;
        Ok(zeroize::Zeroizing::new(key))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoverBody {
    /// The newest `system` file of the operator's directory, and its key.
    system: RecoveryFileBody,
    /// The `code` files of the apps' bundles, each with its key.
    #[serde(default)]
    code: Vec<RecoveryFileBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoverHolderBody {
    /// `org:<id>` or `account:<id>`.
    holder: String,
    /// The holder's newest `holder` file and its key.
    slice: RecoveryFileBody,
    /// Each app's `app` file to bring back, and its key.
    #[serde(default)]
    apps: Vec<RecoveryFileBody>,
    /// The `code` files of those apps' bundles, each with its key.
    #[serde(default)]
    code: Vec<RecoveryFileBody>,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// Bring an organization's or account's apps back from its recovery files
/// in this node's `--recovery-dir` (or `--recover-from`), on a cluster that
/// does not hold them: the holder's own device sends the data key of each
/// file, opened there with its backup key, over the sealed channel, so no
/// key passes the operator; the operator admits the import by signing
/// `cluster / __recover_holder / { holder, slice, apps }` (`428` names it
/// first). This node becomes each app's seed. Answers each app's restore.
pub(super) async fn recover_holder(
    State(node): State<Arc<Node>>,
    Json(b): Json<RecoverHolderBody>,
) -> ApiResult {
    use crate::recovery_disk::{self as disk, Kind};
    use crate::system::{import_holder_args, HolderSlice, ImportedApp};
    let bad = |e: eyre::Report| ApiError::bad_request("BAD_RECOVERY_FILE", &format!("{e:#}"));
    if b.apps.len() + b.code.len() > MAX_RECOVERY_CODE_FILES {
        return Err(ApiError::bad_request(
            "TOO_MANY_FILES",
            &format!("at most {MAX_RECOVERY_CODE_FILES} files"),
        ));
    }
    let holder = parse_holder(&b.holder, false)?;
    let Some(dir) = node
        .config
        .recovery_dir
        .clone()
        .or_else(|| node.config.recover_from.clone())
    else {
        return Err(ApiError::new(
            409,
            "NO_BACKUP_DIR",
            "this node has no --recovery-dir or --recover-from to import from",
        ));
    };
    let me = node.config.node_id;
    if node.sys(|s| s.replica_node(&me).is_none()) {
        return Err(ApiError::bad_request(
            "NOT_A_REPLICA_NODE",
            "send the import to a registered node that holds app replicas",
        ));
    }
    // Nodes of an earlier release would drop what they do not know of the files' state.
    node.require_current_release("importing a holder's apps")
        .await?;
    let at = disk::holder_dir(&dir, &holder);
    let open = |f: &RecoveryFileBody, kind: Kind| -> Result<_, ApiError> {
        let opened = off_workers(|| disk::read(&disk::path_in(&at, &f.file)?)).map_err(bad)?;
        if opened.header.kind != kind || opened.header.holder != holder {
            return Err(bad(eyre::eyre!(
                "{} is not a {} file of {}",
                f.file,
                kind.name(),
                holder.key()
            )));
        }
        Ok((opened, f.key()?))
    };

    let (slice_file, slice_key) = open(&b.slice, Kind::Holder)?;
    node.check_recovery_attestation(&b.slice.file, &slice_file.header)
        .await?;
    let body = off_workers(|| slice_file.whole(&slice_key)).map_err(bad)?;
    let slice: HolderSlice = serde_json::from_slice(&body)
        .map_err(|e| bad(eyre::eyre!("{} holds no slice: {e}", b.slice.file)))?;
    let public_key = slice_file.header.recipient.clone();

    let mut files = Vec::new();
    for f in &b.apps {
        let (opened, key) = open(f, Kind::App)?;
        node.check_recovery_attestation(&f.file, &opened.header)
            .await?;
        let app_id = opened.header.app.clone().unwrap_or_default();
        if !slice.apps.contains_key(&app_id)
            || files.iter().any(|(id, ..): &(String, _, _)| *id == app_id)
        {
            return Err(bad(eyre::eyre!(
                "{} is not one more app of the slice",
                f.file
            )));
        }
        // The key must open it, and its files' segments be here, before the
        // operator is asked to sign.
        node.load_recovery_segments(&at, &app_id, &opened, &key)?;
        files.push((app_id, opened, key));
    }
    let mut code = Vec::new();
    for f in &b.code {
        let (opened, key) = open(f, Kind::Code)?;
        node.check_recovery_attestation(&f.file, &opened.header)
            .await?;
        let hash = opened.header.hash.clone().unwrap_or_default();
        let bytes = off_workers(|| opened.whole(&key)).map_err(bad)?;
        if hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes)) != hash {
            return Err(bad(eyre::eyre!(
                "{} does not hold the code it names",
                f.file
            )));
        }
        code.push((hash, bytes));
    }

    // This node first, then the other replica nodes, as many as the cluster
    // gives an app.
    let replicas: Vec<u64> = node.sys(|s| {
        let mut ids = vec![me];
        ids.extend(s.replica_nodes().map(|n| n.id).filter(|id| *id != me));
        ids.truncate(node.config.replicas.max(1));
        ids
    });
    let imported: Vec<ImportedApp> = files
        .iter()
        .map(|(app_id, opened, ..)| ImportedApp {
            app_id: app_id.clone(),
            replicas: replicas.clone(),
            source: RestoreSource {
                name: opened
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                sha256: opened.header.body_sha256.clone(),
                index: opened.header.index,
            },
        })
        .collect();
    let slice_sha256 = slice_file.header.body_sha256.clone();
    let proof = operator_proof(
        &node,
        "cluster",
        "__recover_holder",
        &import_holder_args(&holder, &slice_sha256, &imported),
        b.operator_proof,
    )?;
    let claimed = files
        .iter()
        .map(|(app_id, ..)| node.begin_move(app_id))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            ApiError::unavailable("these apps are being imported already; retry once that answers")
        })?;
    // In a task of its own, which holds the claims: a caller that disconnects does not leave
    // apps recorded and empty.
    tokio::spawn(async move {
        for (hash, bytes) in &code {
            node.put_code(hash, bytes)?;
        }
        let out = node
            .sys_write(&SystemCmd::ImportHolder {
                holder,
                slice: Box::new(slice),
                slice_sha256,
                public_key,
                seed: me,
                apps: imported,
                at: super::command_time(&node),
                proof,
            })
            .await?;
        for locked in out["lockedPasskeys"].as_array().into_iter().flatten() {
            tracing::warn!(
                account = %locked["account"].as_str().unwrap_or_default(),
                passkeys = locked["locked"].as_u64().unwrap_or_default(),
                "restored passkeys whose sites this cluster does not hold sign in nowhere here"
            );
        }
        let mut restored = Vec::new();
        let mut failed = None;
        for ((app_id, opened, key), moving) in files.into_iter().zip(claimed) {
            let group = out["apps"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["app"] == app_id.as_str()))
                .and_then(|x| x["group"].as_u64())
                .ok_or_else(|| ApiError::internal("the import recorded no group"))?;
            let backup = crate::node::restore::RestoredFrom {
                name: opened
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
                index: opened.header.index,
                format: opened.header.format,
                merod: Some(opened.header.merod.clone()),
                release: Some(opened.header.release.clone()),
            };
            let index = opened.header.index;
            let own = Some(SeedSecrets::Backup { gone: true });
            let done = node
                .seed_with((&app_id, group), index, backup, &moving, own, |g, secrets| {
                    let budget = node.seeded_event_budget();
                    crate::node::restore::fill_from_file(g, &opened, &key, budget, secrets)
                })
                .await;
            match done {
                Ok(done) => restored.push(done),
                // The import is logged and cannot be sent again: the other apps still come back.
                Err(mut e) => {
                    e.message = format!("app {app_id}: {}", e.message);
                    tracing::warn!(app = %app_id, status = e.status, code = %e.code, "an imported app was not restored");
                    let _first = failed.get_or_insert(e);
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(Json(json!(HolderRecovered { apps: restored }))),
        }
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))?
}

/// The most recovery files one listing answers.
pub const MAX_LISTED_RECOVERY_FILES: usize = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoveryFilesQuery {
    /// `operator` (the default), `org:<id>` or `account:<id>`.
    #[serde(default)]
    holder: Option<String>,
}

/// The recovery files of `holder` this node reads (`--recover-from`, else
/// `--recovery-dir`): each one's name, its header as signed and the node's
/// signature over it, so the holder's device checks them before it opens a
/// key. Never a key or a body.
pub(super) async fn ops_recovery_files(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<RecoveryFilesQuery>,
) -> ApiResult {
    use crate::recovery_disk as disk;
    operator(&node, &headers)?;
    let holder = parse_holder(q.holder.as_deref().unwrap_or("operator"), true)?;
    let Some(dir) = node
        .config
        .recover_from
        .clone()
        .or_else(|| node.config.recovery_dir.clone())
    else {
        return Err(ApiError::new(
            409,
            "NO_BACKUP_DIR",
            "this node has no --recover-from or --recovery-dir",
        ));
    };
    let at = disk::holder_dir(&dir, &holder);
    let files = off_workers(|| {
        let mut out = Vec::new();
        for path in disk::files_of(&at, "")?
            .into_iter()
            .take(MAX_LISTED_RECOVERY_FILES)
        {
            let Ok(opened) = disk::read(&path) else {
                continue;
            };
            out.push(RecoveryFile {
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                header: String::from_utf8_lossy(&opened.header_bytes).into_owned(),
                signature: hex::encode(opened.signature),
            });
        }
        Ok::<_, eyre::Report>(out)
    })
    .map_err(|e| ApiError::internal(&format!("{e:#}")))?;
    Ok(Json(json!(RecoveryFiles { holder, files })))
}

/// The most code files one recovery takes.
pub const MAX_RECOVERY_CODE_FILES: usize = 4096;

/// Found the cluster again from its recovery disk: on the founder started
/// with `--bootstrap --recover-from DIR`, the operator sends the keys of its
/// `system` file and the code files (it holds the key they open with); the
/// system state is seeded as a founding from backups seeds it. Every app then
/// waits for `POST /ops/apps/{app}/restore { recovery }`.
pub(super) async fn ops_recover(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<RecoverBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    if b.code.len() > MAX_RECOVERY_CODE_FILES {
        return Err(ApiError::bad_request(
            "TOO_MANY_FILES",
            &format!("at most {MAX_RECOVERY_CODE_FILES} code files"),
        ));
    }
    let system = b.system.key()?;
    let code = b
        .code
        .iter()
        .map(|c| Ok((c.file.clone(), *c.key()?)))
        .collect::<Result<Vec<_>, ApiError>>()?;
    let out = node
        .recover_system((&b.system.file, &system), &code)
        .await?;
    Ok(Json(json!(out)))
}

/// Restore `app_id` from recovery-disk file `r` (see [`ops_restore`]): the
/// file must be the app's, from this cluster, sealed to the key its holder
/// holds now, and open with the key given.
async fn ops_restore_recovery(
    node: Arc<Node>,
    app_id: String,
    r: RecoveryFileBody,
    (use_backup_secrets, signed): (bool, Option<OperatorProofBody>),
) -> ApiResult {
    use crate::recovery_disk::{self as disk, Kind};
    let bad = |e: eyre::Report| ApiError::bad_request("BAD_RECOVERY_FILE", &format!("{e:#}"));
    let Some(dir) = node
        .config
        .recover_from
        .clone()
        .or_else(|| node.config.recovery_dir.clone())
    else {
        return Err(ApiError::new(
            409,
            "NO_BACKUP_DIR",
            "this node has no --recover-from or --recovery-dir to restore from",
        ));
    };
    let app = node.app(&app_id).await?;
    let _joint = refuse_joint_living(&node, &app).await?;
    let me = node.config.node_id;
    if node.sys(|s| s.replica_node(&me).is_none()) {
        return Err(ApiError::bad_request(
            "NOT_A_REPLICA_NODE",
            "send the restore to a registered node that holds app replicas",
        ));
    }
    let holder = node.sys(|s| s.backup_holder(&app));
    let at = disk::holder_dir(&dir, &holder);
    let opened = off_workers(|| disk::read(&disk::path_in(&at, &r.file)?)).map_err(bad)?;
    node.check_recovery_attestation(&r.file, &opened.header)
        .await?;
    let h = &opened.header;
    if h.kind != Kind::App || h.app.as_deref() != Some(app_id.as_str()) {
        return Err(bad(eyre::eyre!(
            "{} is not a recovery file of {app_id}",
            r.file
        )));
    }
    // One an import of another cluster's app named already is restored again from it.
    let imported = (app.restore.as_ref())
        .and_then(|r| r.source.as_ref())
        .is_some_and(|source| source.sha256 == h.body_sha256);
    if (h.cluster != node.config.cluster && !imported) || h.holder != holder {
        return Err(bad(eyre::eyre!(
            "{} was written for {} of cluster {}, not this app's holder here",
            r.file,
            h.holder.key(),
            h.cluster
        )));
    }
    let key = r.key()?;
    // The key must open it before the operator is asked to sign.
    let meta = off_workers(|| opened.app(&key, |_| Ok(()))).map_err(bad)?;
    let bundle = meta.record["bundle"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let compute_bundle = meta.record["computeBundle"].as_str().map(str::to_owned);
    if node.sys(|s| !s.packages.bundles.contains_key(&bundle)) {
        return Err(ApiError::new(
            409,
            "BUNDLE_GONE",
            crate::system::RESTORE_BUNDLE_GONE,
        ));
    }
    refuse_off_lineage(&node, &app, &bundle, compute_bundle.as_deref())?;
    let replicas = restored_replicas(&node, &app, me).await?;
    node.require_current_release("restoring an app").await?;
    let file = disk::path_in(&at, &r.file).map_err(bad)?;
    let source = RestoreSource {
        name: r.file.clone(),
        sha256: h.body_sha256.clone(),
        index: h.index,
    };
    settle_app_statements(&node).await;
    let proof = operator_proof(
        &node,
        &app_id,
        "__restore_app",
        &node.sys(|s| {
            let code = (bundle.as_str(), compute_bundle.as_deref());
            let place = (app.group, replicas.as_slice());
            s.restore_args(&app_id, &source, code, place, use_backup_secrets)
        }),
        signed,
    )?;
    let expected = (node.feature_logged(Feature::OperatorStatements)).then_some(app.group);
    let moving = claim(&node, &app_id)?;
    node.load_recovery_segments(&at, &app_id, &opened, &key)?;
    let index = h.index;
    let backup = crate::node::restore::RestoredFrom {
        name: Some(r.file.clone()),
        index,
        format: h.format,
        merod: Some(h.merod.clone()),
        release: Some(h.release.clone()),
    };
    tokio::spawn(async move {
        let restore = SystemCmd::RestoreApp {
            app_id: app_id.clone(),
            replicas,
            bundle,
            compute_bundle,
            source,
            use_backup_secrets,
            left: None,
            proof,
        };
        let group = logged_restore(&node, &app_id, restore, &file, expected).await?;
        node.seed_with(
            (&app_id, group),
            index,
            backup,
            &moving,
            None,
            |g, secrets| {
                let budget = node.seeded_event_budget();
                crate::node::restore::fill_from_file(g, &opened, &key, budget, secrets)
            },
        )
        .await
        .map(|r| {
            Json(json!(AppRestored {
                use_backup_secrets,
                ..r
            }))
        })
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))?
}

/// Refuses where an app is `now` in another group than the caller `expected`, unless a restore
/// under way `fills` that group from this one's own `source`: it was sent again.
fn require_group(
    now: u64,
    expected: u64,
    fills: Option<&RestoreSource>,
    source: &RestoreSource,
) -> Result<(), ApiError> {
    if now == expected || fills == Some(source) {
        return Ok(());
    }
    Err(crate::node::rejected(crate::system::APP_GROUP_CHANGED))
}

/// Claim `app` for a restore, before it is logged and until its first try ends.
fn claim(node: &Arc<Node>, app: &str) -> Result<crate::node::MoveGuard, ApiError> {
    node.begin_move(app).ok_or_else(|| {
        ApiError::new(
            409,
            "MOVE_IN_PROGRESS",
            "this app's replicas are being moved or restored; retry once that answers",
        )
    })
}

fn refused(e: &BackupError) -> ApiError {
    let status = match e {
        BackupError::NotFound(_) => 404,
        BackupError::Bad(_) | BackupError::Unclear { .. } => 400,
        BackupError::UnknownFormat { .. } | BackupError::NewerRelease { .. } => 409,
    };
    ApiError::new(status, e.code(), &e.to_string())
}

/// The replicas of `app` restored from what node `seed` holds: it first, then the app's other
/// replicas that are still registered, as many as it had. The restored state reaches only nodes on
/// a release the app's owner approved, as a move's does.
pub(super) async fn restored_replicas(
    node: &Node,
    app: &AppRecord,
    seed: u64,
) -> Result<Vec<u64>, ApiError> {
    let mut replicas = vec![seed];
    replicas.extend(node.sys(|s| {
        app.replicas
            .iter()
            .copied()
            .filter(|id| *id != seed && s.replica_node(id).is_some())
            .collect::<Vec<_>>()
    }));
    replicas.truncate(app.replicas.len().max(1));
    // The app's own organization's approvals come from its group, any other approver's from root.
    let (now, org) = node.app_now(&app.app_id, &[]).await?;
    for id in &replicas {
        let release = node.release_of_node(*id).await;
        if !node.sys(|s| s.release_may_hold_in(&now, release.as_deref(), org.as_deref())) {
            return Err(ApiError::forbidden(&format!(
                "node {id} runs release {}, which is not approved for this app",
                release.as_deref().unwrap_or("(not attested yet)")
            )));
        }
    }
    Ok(replicas)
}

/// A pinned instance is restored only from a backup a release of its lineage ships, never one
/// older than its floor; judged before the operator signs, and again at apply.
fn refuse_off_lineage(
    node: &Node,
    app: &AppRecord,
    bundle: &str,
    compute: Option<&str>,
) -> Result<(), ApiError> {
    node.sys(|s| {
        s.ships_on_lineage(app, bundle, compute)?;
        if s.restores_older(app, bundle, compute) {
            return Err(crate::system::LINEAGE_OLDER_RELEASE);
        }
        Ok(())
    })
    .map_err(crate::node::rejected)
}

/// Whether a joint account owns the organization of `app`, which the operator then restores only
/// after a founding left it without its data; judged before they sign, and again at apply.
async fn refuse_joint_living(node: &Node, app: &AppRecord) -> Result<bool, ApiError> {
    let joint = node.sys(|s| s.joint_owns(s.orgs.records.get(&app.org)));
    if joint && app.lacks_its_data() {
        node.require_features(&[Feature::JointRestores]).await?;
    }
    node.sys(|s| s.operator_may_restore(app))
        .map_err(crate::node::rejected)?;
    Ok(joint)
}

/// Restore `app` from a backup this node holds; this node seeds it. Answers
/// `{ app, group, rows, backup: { name, index, format, merod, release }, status }`
/// once every replica holds the restored state.
pub(super) async fn ops_restore(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(b): Json<RestoreBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    operator(&node, &headers)?;
    if b.use_backup_secrets {
        node.require_features(&[Feature::PresentSecrets]).await?;
    }
    let named = [b.backup.is_some(), b.built.is_some(), b.recovery.is_some()];
    if named.into_iter().filter(|n| *n).count() > 1 {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "name one of a backup, a built state and a recovery file",
        ));
    }
    if let Some(r) = b.recovery {
        if b.group.is_some() {
            let why = "a restore from a recovery file names no group";
            return Err(ApiError::bad_request("BAD_REQUEST", why));
        }
        let signed = (b.use_backup_secrets, b.operator_proof);
        return ops_restore_recovery(node, app_id, r, signed).await;
    }
    let app = node.app(&app_id).await?;
    let joint = refuse_joint_living(&node, &app).await?;
    let mut dirs = node.backup_dirs(&app);
    let kept = (b.backup.as_deref()).and_then(|name| node.kept_state(&app_id, name));
    let built = (b.built.as_deref()).map(|name| node.built_state(&app_id, name));
    let kept = match built {
        Some(built) => Some(built.map_err(|e| refused(&e))?),
        None => kept,
    };
    let filling = app.restore.as_ref().filter(|r| !r.awaits_backup());
    // Not named, it is the one the restore under way logged, whatever was backed up since; else of
    // the app's present group, while the app is in one that no restore fills.
    let logged = (filling.and_then(|r| r.source.as_ref()))
        .filter(|s| !s.name.ends_with(crate::recovery_disk::SUFFIX));
    if dirs.is_empty() && kept.is_none() && logged.is_none() {
        return Err(ApiError::new(
            409,
            "NO_BACKUP_DIR",
            "this node has no --backup-dir or --restore-from to restore from",
        ));
    }
    let me = node.config.node_id;
    if node.sys(|s| s.replica_node(&me).is_none()) {
        return Err(ApiError::bad_request(
            "NOT_A_REPLICA_NODE",
            "send the restore to a registered node that holds app replicas",
        ));
    }
    let key = *node.cluster_key();
    // The group a restore is filling is no source; what it is filled from may carry the same
    // group's number, given out again after a founding.
    let usable = |group: u64, name: &str| {
        filling.is_none() || group != app.group || logged.is_some_and(|s| s.name == name)
    };
    let present = app.restore.is_none();
    if present && b.backup.is_none() {
        // The backups there are from before the founding.
        dirs.retain(|dir| node.config.restore_from.as_ref() != Some(dir));
    }
    let counts = |group: u64, name: &str| usable(group, name) && (!present || group == app.group);
    let found = match (kept, &b.backup, logged) {
        (Some(kept), ..) => kept,
        (None, None, Some(source)) => node.logged_backup(&app, source).ok_or_else(|| {
            ApiError::conflict(&format!(
                "this node does not hold {}, the backup the app is being restored from: send the \
                 restore to a node that does, or name a backup",
                source.name
            ))
        })?,
        (None, wanted, _) => off_workers(|| {
            crate::backup::find_in(&dirs, |dir| match wanted {
                Some(name) => crate::backup::find(dir, &key, &app_id, name),
                None => crate::backup::find_newest(dir, &key, &app_id, counts),
            })
        })
        .map_err(|e| match e {
            BackupError::NotFound(of) if present && wanted.is_none() => {
                BackupError::NotFound(format!(
                    "{of} in its present group {}; a backup of an earlier group is taken when \
                     named",
                    app.group
                ))
            }
            e => e,
        })
        .map_err(|e| refused(&e))?,
    };
    if !usable(found.group, &found.name) {
        return Err(ApiError::bad_request(
            "BAD_BACKUP",
            "a backup of the group a restore is filling is not a source; one from before the cluster was founded again may carry that group's number: send the restore once more, then name it",
        ));
    }
    if found.is_unproven() && !b.unproven {
        return Err(ApiError::new(
            409,
            "NOT_PROVEN",
            "nothing proves that this is the state the app had; send unproven to restore it all the same",
        ));
    }
    if joint && found.is_unproven() {
        return Err(ApiError::new(
            409,
            "NOT_PROVEN",
            "nothing proves that this is the state the app had, and the operator alone does not \
             take such a state for the members of a joint account",
        ));
    }
    found
        .check_release(crate::RELEASE_VERSION)
        .map_err(|e| refused(&e))?;
    // A backup from before manifests names its group only in its file name,
    // which nothing seals: it is taken only for the group the app is in now.
    if found.manifest.is_none() && found.group != app.group {
        return Err(ApiError::bad_request(
            "BAD_BACKUP",
            "this backup has no manifest and is not of the app's current group",
        ));
    }
    let (bundle, compute_bundle) =
        off_workers(|| backup_code(&key, &found)).map_err(|e| refused(&e))?;
    if node.sys(|s| !s.packages.bundles.contains_key(&bundle)) {
        return Err(ApiError::new(
            409,
            "BUNDLE_GONE",
            crate::system::RESTORE_BUNDLE_GONE,
        ));
    }
    refuse_off_lineage(&node, &app, &bundle, compute_bundle.as_deref())?;
    let replicas = restored_replicas(&node, &app, me).await?;
    // Nodes of an earlier release would not know the restore's entries.
    node.require_current_release("restoring an app").await?;
    let source = RestoreSource {
        name: found.name.clone(),
        sha256: found.sha256.clone(),
        index: found.index,
    };
    // One sent again leaves the group the first try is filling, not the one the caller named.
    let fills = filling.and_then(|r| r.source.as_ref()) == Some(&source);
    let group = b.group.filter(|_| !fills).unwrap_or(app.group);
    settle_app_statements(&node).await;
    let proof = operator_proof(
        &node,
        &app_id,
        "__restore_app",
        &node.sys(|s| {
            let code = (bundle.as_str(), compute_bundle.as_deref());
            let place = (group, replicas.as_slice());
            s.restore_args(&app_id, &source, code, place, b.use_backup_secrets)
        }),
        b.operator_proof,
    )?;
    let expected = if node.feature_logged(Feature::OperatorStatements) {
        Some(group)
    } else {
        b.group
    };
    let moving = claim(&node, &app_id)?;
    // The restore runs to the end in a task of its own, which holds the
    // guard: a caller that disconnects does not leave it half done.
    tokio::spawn(async move {
        // What the seed hands over must be here before the restore is logged: after,
        // no node but the seed hosts a group that lists it.
        node.fetch_backup_segments(&app_id, &found).await?;
        let restore = SystemCmd::RestoreApp {
            app_id: app_id.clone(),
            replicas,
            bundle,
            compute_bundle,
            source,
            use_backup_secrets: b.use_backup_secrets,
            left: None,
            proof,
        };
        let group = logged_restore(&node, &app_id, restore, &found.path, expected).await?;
        node.seed_restore(&app_id, group, &found, &moving, None)
            .await
            .map(|r| {
                Json(json!(AppRestored {
                    use_backup_secrets: b.use_backup_secrets,
                    ..r
                }))
            })
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))?
}

/// Log `restore` of `app_id`, which this node seeds, once it keeps the secret values to seed it
/// with; dropped again where the log refuses it, or this node has no room left for the state in
/// `file`. Answers the new group, also where the refusal is of a write sent again whose first try
/// was logged.
async fn logged_restore(
    node: &Node,
    app_id: &str,
    mut restore: SystemCmd,
    file: &std::path::Path,
    expected: Option<u64>,
) -> Result<u64, ApiError> {
    let SystemCmd::RestoreApp {
        source,
        use_backup_secrets,
        replicas,
        left,
        ..
    } = &mut restore
    else {
        return Err(ApiError::internal("not a restore"));
    };
    let request = calimero_identity::b64url(&calimero_identity::random::<16>());
    let of = (source.sha256.as_str(), request.as_str());
    let from = node.hold_secrets(app_id, of, *use_backup_secrets).await?;
    if let Some(expected) = expected {
        let app = node.sys(|s| s.apps.records.get(app_id).cloned());
        let fills = app.and_then(|a| a.restore).and_then(|r| r.source);
        if let Err(e) = require_group(from.group, expected, fills.as_ref(), source) {
            node.forget_secrets_of(app_id, &request).await;
            return Err(e);
        }
    }
    // From here on the log refuses it once the app is in another group than `from`.
    *left = (node.feature_logged(Feature::PresentSecrets)).then_some(from);
    let logged = PendingRestore {
        seed: replicas.first().copied(),
        source: Some(source.clone()),
        use_backup_secrets: *use_backup_secrets,
        secrets_as_of: left.and_then(|l| l.secrets_as_of),
    };
    #[cfg(feature = "testing")]
    crate::testing::undo_held(&node.config.data_dir, crate::testing::UndoStep::Write).await;
    // Only now: a backup that lacks bytes is refused first, and those fetched lie on this disk.
    let written = match node.require_room_for(file) {
        Ok(()) => node.sys_write_restore(&restore).await,
        Err(full) => Err(full),
    };
    let e = match written {
        Ok(out) => {
            #[cfg(feature = "testing")]
            if node.loses_upgrade_answer() {
                return Err(ApiError::unavailable("the answer was lost"));
            }
            #[cfg(feature = "testing")]
            crate::testing::undo_held(&node.config.data_dir, crate::testing::UndoStep::Seed).await;
            return out["group"]
                .as_u64()
                .ok_or_else(|| ApiError::internal("the restore recorded no group"));
        }
        // One that was not decided may be logged still: the sweep judges it.
        Err(e) if e.status >= 500 => return Err(e),
        Err(e) => e,
    };
    if let Some(group) = node.logged_into(app_id, from.group, &logged).await {
        return Ok(group);
    }
    node.forget_secrets_of(app_id, &request).await;
    Err(e)
}

/// What `POST /recover/holder` answers: each app restored from the holder's files.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct HolderRecovered {
    apps: Vec<AppRestored>,
}

/// `GET /ops/recovery-files`: a holder and its recovery files, each with its signed header.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RecoveryFiles {
    holder: crate::system::BackupHolder,
    files: Vec<RecoveryFile>,
}

/// A recovery file: its name, its header (JSON text) and the node's signature over it (hex).
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RecoveryFile {
    name: String,
    header: String,
    signature: String,
}

/// A backup holder named in a request: `org:<id>`, `account:<id>`, and with
/// `operator` the operator. The id names a directory under `--recovery-dir`
/// ([`crate::recovery_disk::holder_dir`]), so one that could leave it (a path
/// separator, NUL, `.` or `..`) is refused (security review: `org:../..`).
fn parse_holder(named: &str, operator: bool) -> Result<crate::system::BackupHolder, ApiError> {
    use crate::system::BackupHolder;
    let fits =
        |id: &str| !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\\', '\0']);
    match named.split_once(':') {
        _ if operator && named == "operator" => Ok(BackupHolder::Operator),
        Some(("org", id)) if fits(id) => Ok(BackupHolder::Org(id.to_owned())),
        Some(("account", id)) if fits(id) => Ok(BackupHolder::Account(id.to_owned())),
        _ => Err(ApiError::bad_request(
            "BAD_REQUEST",
            if operator {
                "holder is operator, org:<id> or account:<id>"
            } else {
                "holder is org:<id> or account:<id>"
            },
        )),
    }
}

#[cfg(test)]
mod holder_tests {
    use super::parse_holder;
    use crate::system::BackupHolder;

    /// Security review: a holder id is a directory name under
    /// `--recovery-dir`, so one that leaves it is refused before any file is read.
    #[test]
    fn a_holder_id_never_leaves_the_recovery_dir() {
        for bad in [
            "org:../..",
            "org:..",
            "org:.",
            "account:a/b",
            "account:a\\b",
            "org:a\0b",
            "org:",
            "nobody:x",
        ] {
            assert!(parse_holder(bad, true).is_err(), "{bad}");
        }
        assert!(parse_holder("operator", false).is_err());
        assert_eq!(
            parse_holder("org:acme", false).unwrap(),
            BackupHolder::Org("acme".into())
        );
        assert_eq!(
            parse_holder("account:a.b-c_1", false).unwrap(),
            BackupHolder::Account("a.b-c_1".into())
        );
        assert_eq!(
            parse_holder("operator", true).unwrap(),
            BackupHolder::Operator
        );
    }
}

#[cfg(test)]
mod group_tests {
    use super::{require_group, RestoreSource};

    #[test]
    fn a_restore_goes_on_in_the_group_named_or_in_the_one_it_fills_itself() {
        let [mine, another] = ["mine", "another"].map(|name| RestoreSource {
            name: name.into(),
            sha256: String::new(),
            index: 1,
        });
        assert!(require_group(5, 5, None, &mine).is_ok());
        assert!(require_group(6, 5, Some(&mine), &mine).is_ok());
        for fills in [None, Some(&another)] {
            let e = require_group(6, 5, fills, &mine).unwrap_err();
            assert_eq!((e.status, e.code.as_str()), (409, "APP_GROUP_CHANGED"));
        }
    }
}
