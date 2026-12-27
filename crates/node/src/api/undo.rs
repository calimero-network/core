//! The API's routes for undoing an upgrade from its restore point
//! (`SystemCmd::UndoUpgrade`, `crate::node::restore_points`).

use super::*;
#[allow(
    clippy::wildcard_imports,
    reason = "the handlers read `api.rs`'s items, as every area's module does"
)]
use futures_util::future::{join_all, try_join_all};

use crate::node::FilesState;
use crate::system::cluster_version::Feature;
use crate::types::{AppId, AppRecord, LeftGroup, RestorePoint, UNDO_WINDOW_SECS};

/// How long `POST /apps/{app}/undo` waits for the restored groups to take calls before it
/// answers `restored: false` (the restore goes on; `GET /apps/{app}/undo` follows it).
pub const UNDO_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const UPGRADE_ENTRIES: u64 = 1; // what the upgrade itself adds to the app's log

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UndoBody {
    #[serde(default)]
    confirm: Option<ConfirmBody>,
    /// Undo even where the newest state cannot be kept first: it is lost for good then.
    #[serde(default)]
    without_kept_state: bool,
    /// Undo with the restore points' secret values, not the apps' present ones.
    #[serde(default)]
    use_backup_secrets: bool,
}

/// One app an undo reverts, as the routes answer it: the release it leaves and the one
/// it returns to, when, and what is lost ([`lost_writes`]); `check`: once its files were read.
async fn part_json(node: &Node, a: &AppRecord, p: &RestorePoint, check: bool) -> UndoPart {
    let status = match &p.file {
        Some(f) => Some(node.restore_point_status(&a.app_id, f, check).await),
        None => None,
    };
    let (lost, available) = match (&status, &p.file) {
        (Some(Ok(v)), Some(f)) => {
            // What the app wrote since is its replicas' to say, a majority of them, whether
            // or not the restore point's node still hosts it: that node may be behind.
            let progress = node.group_progress(a).await;
            let missing = v["missing"].as_str().map(|why| Refusal {
                code: "RESTORE_POINT_UNAVAILABLE".to_owned(),
                message: why.to_owned(),
            });
            (Some(lost_writes(v, f.source.index, progress)), missing)
        }
        (Some(Err(e)), _) => (
            None,
            Some(Refusal {
                code: e.code.clone(),
                message: e.message.clone(),
            }),
        ),
        _ => (
            Some(LostWrites {
                entries_since: Some(0),
                last_write_at: None,
                any: Some(false),
            }),
            None,
        ),
    };
    let files = (status.and_then(Result::ok)).map(|v| v["files"].clone());
    UndoPart {
        app: a.app_id.clone(),
        from: p.to_release.clone(),
        to: p.from_release.clone(),
        to_bundle: p.from_bundle.clone(),
        upgraded_at: p.at,
        upgraded_by: p.by.clone(),
        auto: p.by == crate::system::AUTO_UPDATE,
        undo_until: p.at.saturating_add(UNDO_WINDOW_SECS),
        restore_point: p.file.as_ref().map(|f| RestorePointView {
            node: f.node,
            index: f.source.index,
            sha256: f.source.sha256.clone(),
        }),
        undone_at: p.undone_at,
        lost_writes: lost,
        unavailable: available,
        files: files.and_then(|v| serde_json::from_value(v).ok()),
    }
}

/// One app an undo reverts: the release it leaves (`from`) and returns to (`to`, `toBundle`),
/// when and by whom it was upgraded, until when it may be undone, its restore point, and what
/// the undo loses (`null` while the restore point's node does not answer, which `unavailable`
/// says).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UndoPart {
    app: String,
    from: Option<crate::system::PackageRef>,
    to: Option<crate::system::PackageRef>,
    to_bundle: String,
    upgraded_at: u64,
    upgraded_by: String,
    auto: bool,
    undo_until: u64,
    restore_point: Option<RestorePointView>,
    undone_at: Option<u64>,
    lost_writes: Option<LostWrites>,
    unavailable: Option<Refusal>,
    /// How far the check of the restore point's files is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files: Option<FilesState>,
}

/// Where a restore point is: its node, the app log's index it was taken at, its SHA-256.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RestorePointView {
    node: u64,
    index: u64,
    sha256: String,
}

/// What an undo loses: entries since the restore point, the last write (Unix seconds) and
/// whether it wrote since; each `null` when nobody can say.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LostWrites {
    entries_since: Option<u64>,
    last_write_at: Option<u64>,
    any: Option<bool>,
}

/// A refusal: its code and message.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Refusal {
    code: String,
    message: String,
}

/// `GET /apps/{app}/undo`: whether the app's last upgrade may be undone now (else the
/// refusal's `reason`), until when, and each app it reverts.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UndoView {
    app: String,
    available: bool,
    reason: Option<Refusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undo_until: Option<u64>,
    apps: Vec<UndoPart>,
}

/// What `POST /apps/{app}/undo` answers: each app group restored (its restore point's index,
/// `null` when none), whether every group takes calls again, and each app reverted.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct UndoDone {
    app: String,
    groups: serde_json::Map<String, Value>,
    restored: bool,
    /// A later undo or restore gave an app another group than this one did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    overtaken: bool,
    apps: Vec<UndoPart>,
    kept: Vec<KeptState>,
    /// The caller chose the restore points' secret values.
    #[serde(
        rename = "useBackupSecrets",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    use_backup_secrets: bool,
    /// Each app restored whose record has [`AppRecord::secrets_as_of`].
    #[serde(
        rename = "secretsAsOf",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    secrets_as_of: BTreeMap<AppId, u64>,
}

/// The newest state of an app its undo took back: the node that keeps it for a week
/// (`node::KEPT_STATE_FOR`) and the name an operator restores it by there.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct KeptState {
    app: String,
    node: u64,
    backup: String,
    index: u64,
}

/// What an undo loses (`lostWrites`): the app group's entries since the restore point
/// (`entriesSince`, taken at `index`), its last write (`lastWriteAt`, Unix seconds), and
/// `any` when the log holds more since than the upgrade itself, or it wrote after the restore
/// point was taken (`holder`'s `takenAt`), which the restore takes back too. Read from
/// `progress`, the furthest of a majority of the app's current replicas
/// ([`Node::group_progress`]; `None` when no majority answered), never
/// from the restore point's node alone, which may be behind its group even while it hosts
/// the app. Only an applied index at or past `index` counts entries or says no write is
/// lost: a replica behind the restore point has not seen what came after it. What nobody
/// can say is `null`, `any` included: an undo never says it loses no writes it cannot see.
fn lost_writes(
    holder: &Value,
    index: u64,
    progress: Option<crate::node::ReplicaProgress>,
) -> LostWrites {
    let unknown = LostWrites {
        entries_since: None,
        last_write_at: None,
        any: None,
    };
    let taken = holder["takenAt"].as_u64();
    let wrote_since = |ms: u64| taken.is_none_or(|t| ms / 1000 >= t);
    let Some(r) = progress else {
        return unknown;
    };
    let caught_up = r.applied.is_some_and(|i| i >= index);
    let wrote = r.last_write_ms.is_some_and(wrote_since);
    if !caught_up && !wrote {
        return unknown;
    }
    // Past `index`, or a write after the restore point seen even so: a write since is a
    // write lost, whoever saw it, and none is said only by a replica past `index`.
    let entries_since = r.applied.filter(|_| caught_up).map(|i| i - index);
    LostWrites {
        entries_since,
        last_write_at: r.last_write_ms.map(|ms| ms / 1000),
        any: Some(wrote || entries_since.is_some_and(|n| n > UPGRADE_ENTRIES)),
    }
}

/// Whether an undo of `p` would leave the app's group on the compute component `app` runs now:
/// the upgrade changed it and took no file. Not judged for a run's point, whose group may run the
/// component before it still: there the undo makes the record name what the group runs.
fn group_keeps_new_compute(app: &AppRecord, p: &RestorePoint) -> bool {
    app.components.is_app()
        && p.run.is_none()
        && p.file.is_none()
        && p.from_compute != app.compute_bundle
}

/// What an undo of `app` would revert at `now`, and whether it may: `Ok` with each
/// part, or the refusal `UndoUpgrade` would answer, or that of [`group_keeps_new_compute`].
async fn plan(
    node: &Node,
    app: &AppRecord,
    now: u64,
) -> Result<Vec<(AppRecord, RestorePoint)>, ApiError> {
    let parts = node.sys(|s| {
        let set = s.undo_set(&app.app_id)?;
        set.iter()
            .map(|id| {
                let a = s.apps.records.get(id).ok_or("no such app")?;
                let p = a
                    .restore_point
                    .as_ref()
                    .ok_or(crate::system::NO_RESTORE_POINT)?;
                s.may_undo(a, p, now)?;
                s.on_lineage(a, p.from_release.as_ref())?;
                s.undo_release_installed(p)?;
                Ok((a.clone(), p.clone()))
            })
            .collect::<Result<Vec<_>, crate::system::Rejection>>()
    });
    let parts = parts.map_err(crate::node::rejected)?;
    if parts.iter().any(|(a, p)| group_keeps_new_compute(a, p)) {
        return Err(ApiError::new(
            409,
            "RESTORE_POINT_UNAVAILABLE",
            "the upgrade changed the compute component of the app and kept no file to go back to, \
             so it cannot be undone; the app can still be upgraded to another release",
        ));
    }
    Ok(parts)
}

/// Until when all of `points` may be undone together, as the first of them ends.
fn undo_until<'a>(points: impl Iterator<Item = &'a RestorePoint>) -> Option<u64> {
    (points.map(|p| p.at).min()).map(|at| at.saturating_add(UNDO_WINDOW_SECS))
}

/// `GET /apps/{app}/undo`: the upgrade an owner or admin may undo now, for whoever
/// `GET /apps/{app}` admits: `{ app, available, reason, undoUntil, apps }`, each part
/// as [`part_json`] answers it. `available: false` with the refusal's `reason` when there
/// is nothing to undo, the window passed or the app moved on since, or a check found a file of the
/// restore point lost. It starts no such check: an undo does.
async fn app_undo_view(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<UndoView>> {
    let (app, _p) = super::upgrades::readable_app(&node, &headers, &app_id).await?;
    let now = super::command_time(&node);
    let parts = match plan(&node, &app, now).await {
        Ok(parts) => parts,
        Err(e) => {
            return Ok(Json(UndoView {
                app: app.app_id,
                available: false,
                reason: Some(Refusal {
                    code: e.code,
                    message: e.message,
                }),
                undo_until: None,
                apps: Vec::new(),
            }))
        }
    };
    let apps = join_all(parts.iter().map(|(a, p)| part_json(&node, a, p, false))).await;
    let reason = apps.iter().find_map(|a| {
        a.unavailable.as_ref().map(|r| Refusal {
            code: r.code.clone(),
            message: r.message.clone(),
        })
    });
    Ok(Json(UndoView {
        app: app.app_id,
        available: reason.is_none(),
        reason,
        undo_until: undo_until(parts.iter().map(|(_, p)| p)),
        apps,
    }))
}

/// Whether a later undo, restore or move between organizations gave an app its group `now`, after
/// the undo that took it from `from` to `made`. Each organization numbers its own groups, so a
/// later one may be lower.
const fn overtaken(now: u64, from: u64, made: u64) -> bool {
    now != made && now != from
}

/// `POST /apps/{app}/undo`: undo the app's last upgrade within a week of it, with an
/// owner's or admin's passkey over `<app> / __undo_upgrade / SystemState::undo_args`:
/// the app (and the members its unit's upgrade moved) go back to the release they ran
/// and to their restore point's state, whatever they wrote since (the answer's
/// `lostWrites`). Each restore is seeded by the node holding its restore point; the
/// answer waits up to [`UNDO_WAIT`] for every group to take calls (`restored`).
async fn app_undo(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<UndoBody>,
) -> ApiResult {
    let (app, _p) = super::upgrades::readable_app(&node, &headers, &app_id).await?;
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &app.org).await)?;
    if !node.sys_with_org(&app.org, |s, o| s.approves_upgrades_at(o, &actor)) {
        return Err(ApiError::forbidden(crate::system::NOT_AN_UPGRADE_APPROVER));
    }
    let use_backup_secrets = body.use_backup_secrets;
    if use_backup_secrets {
        node.require_features(&[Feature::PresentSecrets]).await?;
    }
    let now = super::command_time(&node);
    let parts = plan(&node, &app, now).await?;
    // Each restore point is on its node and whole, and every node that will hold the
    // restored state may hold the app, before the passkey is asked for.
    let mut apps = BTreeMap::new();
    let mut shown = Vec::new();
    let checked = join_all(parts.iter().map(|(a, p)| part_json(&node, a, p, true))).await;
    for ((a, rp), part) in parts.iter().zip(checked) {
        if let Some(why) = &part.unavailable {
            return Err(ApiError::new(
                409,
                "RESTORE_POINT_UNAVAILABLE",
                &why.message,
            ));
        }
        shown.push(part);
        let replicas = match &rp.file {
            Some(f) => {
                let mut r = vec![f.node];
                r.extend(node.sys(|s| {
                    a.replicas
                        .iter()
                        .copied()
                        .filter(|id| *id != f.node && s.replica_node(id).is_some())
                        .collect::<Vec<_>>()
                }));
                r.truncate(a.replicas.len().max(1));
                for id in &r {
                    let release = node.release_of_node(*id).await;
                    if !node.sys(|s| s.release_may_hold(a, release.as_deref())) {
                        return Err(ApiError::forbidden(&format!(
                            "node {id} runs release {}, which is not approved for this app",
                            release.as_deref().unwrap_or("(not attested yet)")
                        )));
                    }
                }
                r
            }
            None => Vec::new(),
        };
        let _prev = apps.insert(a.app_id.clone(), replicas);
    }
    node.require_current_release("undoing an upgrade").await?;
    let args = node.sys(|s| s.undo_args(apps.keys(), use_backup_secrets));
    let consent = consent(
        &node,
        &p,
        &app.app_id,
        "__undo_upgrade",
        &args,
        body.confirm,
    )
    .await?;
    let kept = if body.without_kept_state {
        Vec::new()
    } else {
        keep_states(&node, &parts).await?
    };
    let standing = node.standing(&app.org, &[&actor]).await?;
    let request = calimero_identity::b64url(&calimero_identity::random::<16>());
    let left = match hold_secrets(&node, &parts, &request, Some(use_backup_secrets)).await {
        Ok(left) if node.feature_logged(Feature::PresentSecrets) => left,
        Ok(_) => BTreeMap::new(),
        Err(e) => {
            let _dropped = hold_secrets(&node, &parts, &request, None).await;
            return Err(e);
        }
    };
    #[cfg(feature = "testing")]
    crate::testing::undo_held(&node.config.data_dir, crate::testing::UndoStep::Write).await;
    // Taken again: a run may have begun during the passkey check and the copies, and the undo wins.
    let now = super::command_time(&node);
    let undo = SystemCmd::UndoUpgrade {
        app_id: app.app_id.clone(),
        apps: apps.clone(),
        actor: actor.clone(),
        at: now,
        use_backup_secrets,
        left,
        consent,
        standing,
    };
    let groups = match node.sys_write_restore(&undo).await {
        Ok(out) => out["groups"].as_object().cloned().unwrap_or_default(),
        // Its answer lost, as where the organization's group got another leader, the undo is sent
        // there again and refused though it is logged.
        Err(e) => match logged_undo(&node, &parts, (&actor, now, use_backup_secrets)).await {
            Some(groups) => groups,
            None => {
                // One that was not decided may be logged still: the sweep judges it.
                if e.status < 500 {
                    let _dropped = hold_secrets(&node, &parts, &request, None).await;
                }
                return Err(e);
            }
        },
    };
    #[cfg(feature = "testing")]
    if node.loses_upgrade_answer() {
        return Err(ApiError::unavailable("the answer was lost"));
    }
    #[cfg(feature = "testing")]
    crate::testing::undo_held(&node.config.data_dir, crate::testing::UndoStep::Seed).await;
    let made = |id: &AppId| groups.get(id).and_then(Value::as_u64);
    // Each restored group seeded by its restore point's holder, then waited for.
    for (id, replicas) in &apps {
        let (Some(group), Some(seed)) = (made(id), replicas.first()) else {
            continue;
        };
        // The undo is logged: its new group's leader takes up a seeding that did not begin.
        if let Err(e) = node.seed_undo(id, group, *seed).await {
            warn!(app = %id, group, status = e.status, code = %e.code, "an undo's group is not being filled yet; it is taken up again later");
        }
    }
    let deadline = tokio::time::Instant::now() + UNDO_WAIT;
    // `None` while the groups are filled; whether they are this undo's, once that ended.
    let ended = |s: &crate::system::SystemState| {
        let now = |id: &AppId| Some((s.apps.records.get(id)?, made(id)));
        let mut all = (parts.iter()).filter_map(|(a, _)| Some((a.group, now(&a.app_id)?)));
        if all.any(|(from, (a, made))| made.is_some_and(|made| overtaken(a.group, from, made))) {
            return Some(false);
        }
        let there = |(a, group): (&AppRecord, Option<u64>)| {
            a.restore.is_none() && group.is_none_or(|group| a.group == group)
        };
        apps.keys().filter_map(now).all(there).then_some(true)
    };
    let ended = loop {
        let mut ended = if node.sys_fresh().await {
            node.sys(ended)
        } else {
            None
        };
        // Root's record may be of an undo before this one.
        if ended == Some(false) && !overtaken_now(&node, &parts, &groups).await {
            ended = None;
        }
        if ended.is_some() || tokio::time::Instant::now() >= deadline {
            break ended;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    };
    let secrets_as_of = if ended == Some(true) {
        let as_of = |s: &crate::system::SystemState, id: &AppId| {
            let app = s.apps.records.get(id).filter(|_| made(id).is_some())?;
            Some((id.clone(), app.secrets_as_of?))
        };
        node.sys(|s| apps.keys().filter_map(|id| as_of(s, id)).collect())
    } else {
        BTreeMap::new()
    };
    Ok(Json(json!(UndoDone {
        app: app.app_id,
        groups,
        restored: ended == Some(true),
        overtaken: ended == Some(false),
        apps: shown,
        kept,
        use_backup_secrets,
        secrets_as_of,
    })))
}

/// Whether an app of `parts` left the group in `groups` this undo gave it, as its organization's own
/// group has it now.
async fn overtaken_now(
    node: &Node,
    parts: &[(AppRecord, RestorePoint)],
    groups: &serde_json::Map<String, Value>,
) -> bool {
    let left = join_all(parts.iter().map(|(a, _)| async move {
        let made = groups.get(&a.app_id).and_then(Value::as_u64)?;
        let now = node.app_now(&a.app_id, &[]).await.ok()?.0;
        Some(overtaken(now.group, a.group, made))
    }));
    left.await.contains(&Some(true))
}

/// The new group of each app of `parts` where the undo `actor` made at `at`, with that choice of
/// secret values, is the last move of every one, as its organization's own group has it now.
async fn logged_undo(
    node: &Node,
    parts: &[(AppRecord, RestorePoint)],
    (actor, at, use_backup_secrets): (&str, u64, bool),
) -> Option<serde_json::Map<String, Value>> {
    let logged = join_all(parts.iter().map(|(a, p)| async move {
        let now = node.app_now(&a.app_id, &[]).await.ok()?.0;
        let last = now.last_upgrade?;
        let chosen = now
            .restore
            .is_none_or(|r| r.use_backup_secrets == use_backup_secrets);
        let ours = last.undo && last.by == actor && last.at == at && chosen;
        let group = p.file.as_ref().map(|_| now.group);
        let moved = group.is_none_or(|group| group != a.group);
        (ours && moved).then(|| (a.app_id.clone(), json!(group)))
    }));
    logged.await.into_iter().collect()
}

/// Has the node that seeds each app of `parts` keep the secret values it seeds it with for the
/// undo `request`, or with no `use_backup` drop them again ([`Node::undo_secrets_on`]). Answers the
/// group each leaves. Every one
/// is answered or has failed when this answers. One whose connection broke may still run on its
/// node, and keep values after they were to be dropped: the sweep takes those.
async fn hold_secrets(
    node: &Node,
    parts: &[(AppRecord, RestorePoint)],
    request: &str,
    use_backup: Option<bool>,
) -> Result<BTreeMap<AppId, LeftGroup>, ApiError> {
    let seeded = (parts.iter()).filter_map(|(a, p)| Some((a, p.file.as_ref()?)));
    let held = seeded.map(|(a, f)| async move {
        let hold = use_backup.map(|chosen| (f.source.sha256.as_str(), chosen));
        let asked = node.undo_secrets_on(f.node, (&a.app_id, request), hold);
        Ok(asked.await?.map(|left| (a.app_id.clone(), left)))
    });
    let held: Result<Vec<_>, ApiError> = join_all(held).await.into_iter().collect();
    Ok(held?.into_iter().flatten().collect())
}

/// Keep the newest state of each app of `parts` whose group an undo replaces; none of an undo
/// sent again, whose group is replaced already. `409 NEWEST_STATE_NOT_KEPT` when one cannot be.
async fn keep_states(
    node: &Node,
    parts: &[(AppRecord, RestorePoint)],
) -> Result<Vec<KeptState>, ApiError> {
    #[cfg(feature = "testing")]
    crate::testing::undo_held(&node.config.data_dir, crate::testing::UndoStep::Keep).await;
    let replaced = (parts.iter()).filter(|(_, p)| p.file.is_some() && p.undone_at.is_none());
    try_join_all(replaced.map(|(a, _)| async move {
        let kept = node.keep_state(a).await;
        crate::node::require_caught_up(node.sys_fresh().await)?;
        let moved = |s: &crate::system::SystemState| {
            (s.apps.records.get(&a.app_id)).is_some_and(|now| now.group != a.group)
        };
        if node.sys(moved) {
            return Err(ApiError::unavailable(
                "the app was moved to a new group meanwhile; try again",
            ));
        }
        let file = kept.map_err(|e| {
            ApiError::new(
                409,
                "NEWEST_STATE_NOT_KEPT",
                &format!(
                    "the app's newest state could not be kept, so nothing was undone: {}. Try \
                     again, or send withoutKeptState to undo and lose it for good",
                    e.message
                ),
            )
        })?;
        Ok(KeptState {
            app: a.app_id.clone(),
            node: file.node,
            backup: file.source.name,
            index: file.source.index,
        })
    }))
    .await
}

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new().route("/apps/{app}/undo", get(app_undo_view).post(app_undo))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::ReplicaProgress;

    #[test]
    fn an_undo_is_overtaken_by_any_other_group_than_its_own() {
        let (from, made) = (20, 21);
        assert!(overtaken(22, from, made) && overtaken(3, from, made));
        assert!(!overtaken(made, from, made));
        assert!(!overtaken(from, from, made), "not applied here yet");
    }

    #[test]
    fn several_apps_are_undone_until_the_first_of_their_windows_ends() {
        let point = |at: u64| -> RestorePoint {
            let point = json!({ "fromBundle": "a", "toBundle": "b", "at": at, "by": "o" });
            serde_json::from_value(point).unwrap()
        };
        let points = [point(30), point(10), point(20)];
        assert_eq!(undo_until(points.iter()), Some(10 + UNDO_WINDOW_SECS));
    }

    #[test]
    fn a_changed_compute_component_without_a_file_is_undone_only_where_a_run_recorded_it() {
        let undoable = |components: &str, runs: &str, run: Value, file: Value| {
            let app = json!({
                "appId": "a", "name": "a", "group": 3, "bundle": "b", "owner": "o", "org": "g",
                "replicas": [1], "createdAt": 0, "computeBundle": runs, "components": components,
            });
            let point = json!({
                "fromBundle": "b", "fromCompute": "j1", "toBundle": "b", "at": 1, "by": "o",
                "run": run, "file": file,
            });
            let (app, point) = (serde_json::from_value(app), serde_json::from_value(point));
            !group_keeps_new_compute(&app.unwrap(), &point.unwrap())
        };
        let source = json!({ "name": "s", "sha256": "ab", "index": 1 });
        let file = json!({ "node": 1, "group": 3, "source": source });
        assert!(!undoable("app", "j2", Value::Null, Value::Null));
        assert!(undoable("app", "j2", json!("run"), Value::Null), "a run's");
        assert!(undoable("app", "j2", Value::Null, file), "with a file");
        assert!(undoable("app", "j1", Value::Null, Value::Null), "same code");
        assert!(undoable("computeOnly", "j2", Value::Null, Value::Null));
    }

    /// What [`super::lost_writes`] answers, as the JSON the routes write.
    fn lost_writes(holder: &Value, index: u64, progress: Option<ReplicaProgress>) -> Value {
        json!(super::lost_writes(holder, index, progress))
    }

    #[test]
    fn lost_writes_are_unknown_when_no_replica_answers_never_none() {
        let holder = json!({
            "hosted": false, "entriesSince": null, "lastWriteMs": null, "takenAt": 100,
        });
        // The holder alone would read as no writes: never answered so.
        let unknown = lost_writes(&holder, 3, None);
        assert_eq!(
            unknown,
            json!({ "entriesSince": null, "lastWriteAt": null, "any": null })
        );
        // A current replica says what it wrote since.
        let read = lost_writes(
            &holder,
            3,
            Some(ReplicaProgress {
                applied: Some(7),
                last_write_ms: Some(150_000),
            }),
        );
        assert_eq!(
            read,
            json!({ "entriesSince": 4, "lastWriteAt": 150, "any": true })
        );
        // A replica on a release before has no index: it cannot show it is past the
        // restore point, so its old last write says nothing either.
        let older = lost_writes(
            &holder,
            3,
            Some(ReplicaProgress {
                applied: None,
                last_write_ms: Some(50_000),
            }),
        );
        assert_eq!(
            older,
            json!({ "entriesSince": null, "lastWriteAt": null, "any": null })
        );
        // A replica that has not applied up to the restore point (index 3) is behind:
        // what it says of writes since is unknown, never `0` and `false`.
        let lagging = lost_writes(
            &holder,
            3,
            Some(ReplicaProgress {
                applied: Some(2),
                last_write_ms: Some(50_000),
            }),
        );
        assert_eq!(
            lagging,
            json!({ "entriesSince": null, "lastWriteAt": null, "any": null }),
            "a lagging replica never says nothing is lost"
        );
        // Behind, yet it saw a write after the restore point: that write is lost.
        let seen = lost_writes(
            &holder,
            3,
            Some(ReplicaProgress {
                applied: Some(2),
                last_write_ms: Some(150_000),
            }),
        );
        assert_eq!(
            seen,
            json!({ "entriesSince": null, "lastWriteAt": 150, "any": true })
        );
        // Past it and no write since: nothing is lost.
        let none = lost_writes(
            &holder,
            3,
            Some(ReplicaProgress {
                applied: Some(3),
                last_write_ms: Some(50_000),
            }),
        );
        assert_eq!(
            none,
            json!({ "entriesSince": 0, "lastWriteAt": 50, "any": false })
        );
        // The upgrade's own entry is no write; one more is, though its time is from before the
        // restore point was written.
        for (applied, any) in [(4, false), (5, true)] {
            let earlier = Some(ReplicaProgress {
                applied: Some(applied),
                last_write_ms: Some(50_000),
            });
            assert_eq!(
                lost_writes(&holder, 3, earlier),
                json!({ "entriesSince": applied - 3, "lastWriteAt": 50, "any": any })
            );
        }
        // The holder hosting the app but behind its group: its own count is never read; the
        // majority's furthest is.
        let hosted = json!({
            "hosted": true, "entriesSince": 0, "lastWriteMs": null, "takenAt": 100,
        });
        assert_eq!(
            lost_writes(
                &hosted,
                3,
                Some(ReplicaProgress {
                    applied: Some(5),
                    last_write_ms: Some(120_000),
                }),
            ),
            json!({ "entriesSince": 2, "lastWriteAt": 120, "any": true })
        );
    }
}
