//! Restoring an app from its sealed backup (`POST /ops/apps/{app}/restore`,
//! `crate::backup`).
//!
//! The log records the operator's decision (`SystemCmd::RestoreApp`): the app
//! moves to a new group, on the bundle the backup's state runs, with this node,
//! which holds the backup, as its seed and first replica. The seed then
//!
//! 1. forms the new group alone (`ensure_app_group` names only the seed as a
//!    voter while the restore is under way) and leads it;
//! 2. replaces the group's empty state with the backup's rows, sealed again
//!    for the new group, and with the app's present secret values
//!    (`calimero_log::Group::replace_state_rows`, `super::present_secrets`);
//! 3. appends `componentRestored`, so the new group's run ids continue past
//!    every term the restored state carries (`ComponentHead::id_term_base`);
//! 4. builds a snapshot through that entry and purges its log through it, so
//!    a replica added from now on can only catch up from that snapshot;
//! 5. hands the others the bundle and blobs, adds them as learners and makes
//!    them voters, as a move does;
//! 6. records `FinishRestore`, and the app takes calls again.
//!
//! The old group is stopped on every replica once the directory names the new
//! one (`Node::reconcile`), so nothing written to the old group after the
//! backup survives: the restore is a rollback of that app to the backup, which
//! is why it is the operator's signed decision.
//!
//! Before the restore is logged, the seed puts every segment the backup's files
//! list in its own store ([`Node::fetch_backup_segments`]), from the nodes that
//! host the app's current group: only a hosted group's files are served
//! (`internal/segment`), and once the restore is logged no group lists them but
//! the seed's. A segment no node gives refuses the restore
//! (`409 RECOVERY_SEGMENTS_MISSING`) before anything changes, so a seed that
//! held no replica of the app (it held one before the app moved) has what it
//! hands over.
//!
//! A seed that stops half way leaves the restore under way (calls answer
//! `409 APP_RESTORING`) until it is ended: every [`RESUME_AFTER`] the new
//! group's leader takes the restore up again from where it stopped
//! (`Node::resume_restore`), from step 3 once the group holds the backup's
//! state, else, on the seed, from the backup it logged, in its `--backup-dir`
//! or among its restore points. Sending the restore again starts over in a newer group.
//! [Storage](https://calimero-network.github.io/core/protocol/storage/) has the
//! backups' design.
//!
//! A cluster is founded again from its backups the same way, one level up
//! ([`Node::refound`], `merod run --bootstrap --restore-from DIR`): the
//! founder takes the cluster's own K_c from the copy kept for its release
//! (`backup::cluster_key_from`), forms the system group alone, seeds it with
//! the newest system backup, made the state of the new fleet
//! (`system::refound`), snapshots and purges its log, and the other nodes join
//! as registered learners, catching up from that snapshot. Every app then
//! waits for its own backup (`PendingRestore::AWAITING_BACKUP`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use calimero_log::state_copy::COPY_FORMAT;
use calimero_log::{Group, GroupId, NodeId, PortableRow, WriteError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};
use zeroize::Zeroizing;

use super::present_secrets::{stage_with, SeedSecrets};
use super::{MoveGuard, Node, SYSTEM_GROUP};
use crate::api::ops::hold_with_files_on;
use crate::app::AppMachine;
use crate::backup::copy::Copy;
use crate::backup::{BackupError, Found, SegmentHash};
use crate::cluster_key::{is_being_founded, Founding};
use crate::component::ComponentCmd;
use crate::error::ApiError;
use crate::system::{normalize_addr, FoundedAgain, SystemCmd, SystemMachine, SystemState};
use crate::types::{AppRecord, Invite, NodeRecord, NodeRole, RestoreSource};

/// How long the seed waits for its new group to elect it, for a snapshot and
/// for the purge.
pub const SEED_WAIT: Duration = Duration::from_secs(30);

/// The most invites, and used proofs, one `RestoreTenant` holds: well under an entry's size.
const RESTORED_INVITES: usize = 100;
const RESTORED_PROOFS: usize = 4096;

/// How long the seed waits for each other replica to catch up as a learner, and a replica move
/// for a node that gets no further.
pub const JOIN_WAIT: Duration = Duration::from_secs(120);

/// How long a node may take to serve one missing segment to an undo's check.
const CHECK_ANSWER_WAIT: Duration = Duration::from_secs(5);
/// ... and to a restore: less than one request may take, so a node that is silent is told apart.
const RESTORE_ANSWER_WAIT: Duration = Duration::from_secs(25);
const _: () = assert!(RESTORE_ANSWER_WAIT.as_secs() < super::SHARED_HTTP_TIMEOUT.as_secs());

/// What a call, view or upgrade of an app under restore answers.
pub const APP_RESTORING: &str = "APP_RESTORING";

/// How long a restore stays stopped (or unseen, after a start) before the new group's
/// leader takes it up again ([`Node::resume_restore`]).
pub const RESUME_AFTER: Duration = Duration::from_secs(30);
/// How many of the segments a restore lacks its refusal names.
pub(super) const MISSING_NAMED: usize = 20;
/// How many times a state's file its restore may take of the disk: its rows, and those the store
/// has yet to merge.
const RESTORE_TAKES: u64 = 2;

/// The restores under way on this node, by app: `None` while one is seeding, else when the last
/// try ended or the restore was first seen, so a stopped one is taken up again after
/// [`RESUME_AFTER`] and never while another try runs.
#[derive(Default)]
pub(crate) struct Seeding(Mutex<HashMap<String, Option<tokio::time::Instant>>>);

impl Seeding {
    /// Seeding `app` now, until the guard drops.
    pub(super) fn begin(&self, app: &str) -> SeedingGuard<'_> {
        let _prev = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(app.to_owned(), None);
        SeedingGuard {
            seeding: self,
            app: app.to_owned(),
        }
    }

    /// Whether `app`'s restore is due to be taken up again: no try runs and none ended,
    /// nor was it first seen, within `after`. A first sighting only starts the
    /// wait, so the try that logged the restore seeds it. A node that does not lead the group
    /// (`leads`) waits anew once it does: another leader's move may have its last write left.
    fn due(&self, app: &str, leads: bool, after: Duration) -> bool {
        let now = tokio::time::Instant::now();
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !leads {
            all.retain(|id, tried| id != app || tried.is_none());
            return false;
        }
        match all.get(app) {
            None => {
                let _prev = all.insert(app.to_owned(), Some(now));
                false
            }
            Some(Some(at)) if now.duration_since(*at) >= after => {
                let _prev = all.insert(app.to_owned(), Some(now));
                true
            }
            Some(_) => false,
        }
    }

    /// Forget every app but those under restore now on this node.
    pub(crate) fn keep_only(&self, apps: &BTreeSet<String>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|app, running| running.is_none() || apps.contains(app));
    }
}

pub(super) struct SeedingGuard<'a> {
    seeding: &'a Seeding,
    app: String,
}

impl Drop for SeedingGuard<'_> {
    fn drop(&mut self) {
        let _prev = self
            .seeding
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(self.app.clone(), Some(tokio::time::Instant::now()));
    }
}

/// `409 APP_RESTORING`.
pub(crate) fn app_restoring() -> ApiError {
    ApiError::new(
        409,
        APP_RESTORING,
        "this app is being restored from a backup; retry once the restore answers",
    )
}

impl Node {
    /// `409 APP_RESTORING` while `app` is being restored: its new group holds
    /// the backup on the seed alone, or not yet. Judged on fresh system state,
    /// so a node that has not applied the restore's end yet does not refuse.
    pub(crate) async fn refuse_while_restoring(&self, app: &AppRecord) -> Result<(), ApiError> {
        if app.restore.is_none() {
            return Ok(());
        }
        let _caught_up = self.sys_fresh().await;
        if self.sys(|s| {
            s.apps
                .records
                .get(&app.app_id)
                .is_none_or(|a| a.restore.is_none())
        }) {
            return Ok(());
        }
        Err(app_restoring())
    }
}

/// Writes the app of the recovery file `opened` into the new group `g`; how many rows. `budget`:
/// [`Node::seeded_event_budget`].
pub(crate) fn fill_from_file(
    g: &Group<AppMachine>,
    opened: &crate::recovery_disk::Opened,
    key: &[u8; 32],
    budget: Option<u64>,
    secrets: &SeedSecrets,
) -> eyre::Result<u64> {
    fill_rows(g, budget, secrets, |stage| {
        opened.app(key, stage).map(|_meta| ())
    })
}

/// Replaces `g`'s state with the backup's `rows` as a restored app starts with them, its secret
/// values those of `secrets`.
fn fill_rows(
    g: &Group<AppMachine>,
    budget: Option<u64>,
    secrets: &SeedSecrets,
    rows: impl FnOnce(&mut dyn FnMut(PortableRow) -> eyre::Result<()>) -> eyre::Result<()>,
) -> eyre::Result<u64> {
    g.replace_state_rows(|stage| {
        stage_with(secrets, stage, |stage| {
            rows(&mut |row| match row {
                PortableRow::Plain { key, value } => {
                    match crate::app::restored_row(&key, value, budget)? {
                        Some(value) => stage(PortableRow::Plain { key, value }),
                        None => Ok(()),
                    }
                }
                hidden @ PortableRow::Hidden { .. } => stage(hidden),
            })
        })
    })
}

/// The bundle and compute component the backed-up state runs, read from its
/// head; reading it opens every frame and row of the backup, so a backup that
/// does not open under this cluster's key, or is cut short, is refused here.
pub(crate) fn backup_code(
    cluster_key: &[u8; 32],
    found: &Found,
) -> Result<(String, Option<String>), BackupError> {
    let bad = |e: &dyn std::fmt::Display| {
        BackupError::Bad(format!("{}/{}: {e}", found.subject, found.name))
    };
    let mut head = None;
    calimero_log::read_snapshot_file(
        cluster_key,
        found.group,
        &found.snapshot_id,
        &found.path,
        |key, value| {
            if key == crate::app::rows::HEAD {
                head = Some(value.to_vec());
            }
            Ok(())
        },
    )
    .map_err(|e| bad(&format!("the backup does not open on this cluster: {e:#}")))?;
    let head = head.ok_or_else(|| bad(&"the backup holds no app state"))?;
    let (bundle, compute) = crate::app::backup_code(&head).map_err(|e| bad(&e))?;
    let bundle = bundle.ok_or_else(|| bad(&"the backed-up app never ran a bundle"))?;
    Ok((bundle, compute))
}

/// Whether the snapshot file `path` of `group` holds an app's state: one that a replica wrote
/// before it got its copy holds none.
pub(crate) fn holds_app(
    cluster_key: &[u8; 32],
    group: GroupId,
    snapshot_id: &str,
    path: &Path,
) -> eyre::Result<bool> {
    let mut head = None;
    let read = calimero_log::read_snapshot_file(cluster_key, group, snapshot_id, path, |k, v| {
        if k == crate::app::rows::HEAD {
            head = Some(v.to_vec());
            eyre::bail!("the row looked for");
        }
        Ok(())
    });
    match head {
        Some(head) => Ok(crate::app::backup_code(&head)?.0.is_some()),
        None => read.map(|()| false),
    }
}

/// What [`Node::files_missing`] takes for a segment that is here, and how long it waits for one.
#[derive(Clone, Copy)]
pub(super) enum Look<'a> {
    /// Its row in the index.
    Listed,
    /// Its bytes, read and checked, but for those an earlier check found: these are noted here. Ends
    /// at the first one that no node has.
    Checked(&'a Mutex<HashSet<String>>),
    /// Its bytes, read and checked: a restore must end with them.
    Read,
}

impl Look<'_> {
    /// How long a node may take to serve one missing segment.
    const fn answer_wait(self) -> Duration {
        match self {
            Self::Listed | Self::Checked(_) => CHECK_ANSWER_WAIT,
            Self::Read => RESTORE_ANSWER_WAIT,
        }
    }
}

pub(super) fn noted(read: &Mutex<HashSet<String>>) -> std::sync::MutexGuard<'_, HashSet<String>> {
    read.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What [`Node::files_missing`] found: how many files lack a segment, those segments, how many
/// nodes did not say whether they have one, and whether this node could not store one it got.
pub(super) struct Missing {
    pub(super) files: usize,
    pub(super) segments: HashSet<SegmentHash>,
    pub(super) silent: usize,
    pub(super) unkept: bool,
}

/// How long the founder waits for a node of the cluster backed up to answer
/// at its old address, before founding the cluster again.
pub const OLD_NODE_PROBE: Duration = Duration::from_secs(3);

/// Refuses where a restore into `g` ended with nothing in it: its seed purges the log before the end.
fn require_filled(g: &Group<AppMachine>) -> Result<(), ApiError> {
    g.purged().map(|_| ()).ok_or_else(|| {
        ApiError::conflict(
            "the restore was ended before the backup was in the app's new group: restore it again",
        )
    })
}

/// The state a backup of system-family group `group` (the system group, or a
/// tenant group) holds: its rows, read into a state held whole.
fn state_of_group(cluster_key: &[u8; 32], found: &Found, group: u64) -> eyre::Result<SystemState> {
    if found.group != group {
        eyre::bail!("{} is not a backup of group {group}", found.name);
    }
    let mut rows = Vec::new();
    if found.format() == COPY_FORMAT {
        let copy = Copy::of_backup(cluster_key, found)?;
        let _read = copy.rows(cluster_key, |key, value| {
            rows.push((key.to_vec(), value));
            Ok(())
        })?;
    } else {
        calimero_log::read_snapshot_file(
            cluster_key,
            found.group,
            &found.snapshot_id,
            &found.path,
            |key, value| {
                rows.push((key.to_vec(), value.to_vec()));
                Ok(())
            },
        )?;
    }
    if rows.is_empty() && group == SYSTEM_GROUP {
        eyre::bail!("{} holds no system state", found.name);
    }
    SystemState::from_rows(rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice())))
}

/// `e`, why the cluster is not founded, without what may name a file: a code and a sentence.
pub(super) fn why_not_founded(e: &eyre::Report) -> String {
    let (code, why) = match e.downcast_ref::<BackupError>() {
        Some(e @ BackupError::NotFound(_)) => (e.code(), "a backup is missing"),
        Some(e @ (BackupError::Bad(_) | BackupError::Unclear { .. })) => (
            e.code(),
            "a backup is not good, or it is not clear which is the newest",
        ),
        Some(e @ BackupError::UnknownFormat { .. }) => (
            e.code(),
            "a backup is of a format this release does not read",
        ),
        Some(e @ BackupError::NewerRelease { .. }) => {
            (e.code(), "a backup was written by a newer release")
        }
        None => ("NOT_FOUNDED", "the node's log says why"),
    };
    format!("{code}: {why}")
}

/// The state to found group `group` of the system family from: its newest backup in `dir`; `None`
/// when its directory is not there or lists none of it. With it, when that was written (Unix
/// seconds). Anything else stops the founding, before
/// anything is seeded.
fn founding_state(
    dir: &std::path::Path,
    cluster_key: &[u8; 32],
    subject: &str,
    group: u64,
) -> eyre::Result<Option<(SystemState, u64)>> {
    let refused = |e: BackupError| {
        let code = e.code();
        eyre::Report::from(e).wrap_err(code)
    };
    let found = match crate::backup::find_newest(dir, cluster_key, subject, |g, _| g == group) {
        Err(BackupError::NotFound(_)) => {
            warn!(group, subject = %subject, "a cluster founded again has no backup of a group");
            return Ok(None);
        }
        found => found.map_err(refused)?,
    };
    found
        .check_release(crate::RELEASE_VERSION)
        .map_err(refused)?;
    let state = state_of_group(cluster_key, &found, group)
        .map_err(|e| format!("{subject}/{} does not open: {e:#}", found.name))
        .map_err(|why| refused(BackupError::Bad(why)))?;
    let written_at = found.manifest.as_ref().map_or(0, |m| m.written_at);
    info!(
        group,
        index = found.index,
        written_at,
        "founding a group again from its backup"
    );
    Ok(Some((state, written_at)))
}

/// Say how current the organizations' own backups are, of which `written` holds when each was
/// written (`None`: it has none): a node's directory holds only those it backed up.
fn log_tenant_backups(written: &[Option<u64>], now: u64) {
    let oldest = written.iter().flatten().min();
    warn!(
        organizations = written.len(),
        without_backup = written.iter().filter(|w| w.is_none()).count(),
        oldest_backup_secs = oldest.map(|at| now.saturating_sub(*at)),
        "each organization's pending invites and used proofs are as of its own backup"
    );
}

/// Refuse a system backup an earlier release than the sharded system group wrote: it holds
/// organizations no tenant group holds, which no group of this release serves (their every
/// write would wait and be refused as on the wrong shard). 1.0.0-rc.40 is a hard cutover
/// ([Format versions](https://calimero-network.github.io/core/protocol/storage/#format-versions)).
fn refuse_unsharded(state: &SystemState) -> eyre::Result<()> {
    let unsharded = state
        .orgs
        .records
        .keys()
        .filter(|o| !state.tenant_groups.contains_key(*o))
        .count();
    if unsharded > 0 {
        eyre::bail!(
            "the system backup holds {unsharded} organization(s) with no tenant group: an earlier \
             release than 1.0.0-rc.40 wrote it, before the system group was sharded (a hard \
             cutover), and this release does not read it; recreate the cluster"
        );
    }
    Ok(())
}

/// What a tenant group's backup holds that root's mirror does not: its pending invites (by key),
/// the proofs it used and its operator time.
#[derive(Debug, Serialize, Deserialize)]
struct TenantRestore {
    invites: Vec<(String, Invite)>,
    used_proofs: Vec<String>,
    #[serde(default)]
    operator_time: u64, // moved only by proofs used, so never without any
}

impl TenantRestore {
    /// Of `org`, whose tenant group's state is `tenant`.
    fn of(org: &str, tenant: SystemState) -> Self {
        Self {
            invites: (tenant.orgs.invites.into_inner().into_iter())
                .filter(|(_, i)| i.org == org)
                .collect(),
            used_proofs: tenant.used_proofs.keys().collect(),
            operator_time: *tenant.operator_time,
        }
    }

    /// The entries that write it back into `org`'s tenant group.
    fn cmds(&self, org: &str) -> Vec<SystemCmd> {
        let cmd = |invites: &[(String, Invite)], used_proofs: &[String]| SystemCmd::RestoreTenant {
            org: org.to_owned(),
            invites: invites.to_vec(),
            used_proofs: used_proofs.to_vec(),
            operator_time: self.operator_time,
        };
        let invites = self.invites.chunks(RESTORED_INVITES).map(|i| cmd(i, &[]));
        let proofs = self.used_proofs.chunks(RESTORED_PROOFS);
        invites.chain(proofs.map(|p| cmd(&[], p))).collect()
    }
}

/// The node row that keeps `org`'s [`TenantRestore`].
fn tenant_restore_row(org: &str) -> String {
    format!("tenant-restore/{org}")
}

impl Node {
    /// On the founder of a cluster founded again (`--bootstrap
    /// --restore-from DIR`), while its system state is empty: seed the system
    /// group, which it is the only member of, with the newest system backup in
    /// `DIR`, made the state of this fleet (`system::refound`), and make that
    /// the only way the other nodes catch up.
    ///
    /// Refused, leaving the state empty, when a backup of the system group or a
    /// tenant group is not good ([`founding_state`]), when the system's names another governance or operator key
    /// than this node's configuration (the node attests its governance), or
    /// while a replica node of the cluster backed up still answers at an
    /// address the new fleet does not reuse: two live clusters must never
    /// share one K_c.
    async fn refound(&self, dir: &Path) -> eyre::Result<()> {
        let key = self.cluster_key;
        let (mut state, written_at) =
            super::off_workers(|| founding_state(dir, &key, crate::backup::SYSTEM, SYSTEM_GROUP))?
                .ok_or_else(|| {
                    let none = BackupError::NotFound("of the system group".into());
                    let why = format!("{} holds no system backup", dir.display());
                    eyre::Report::from(none).wrap_err(why)
                })?;
        refuse_unsharded(&state)?;
        let unknown = super::off_workers(|| {
            crate::backup::tenants_beside(dir, |org| state.tenant_groups.contains_key(org))
        });
        if unknown > 0 {
            warn!(
                organizations = unknown,
                "the directory holds backups of organizations the system backup does not name; \
                 they are left out"
            );
        }
        self.check_same_deployment(&state)?;
        self.refuse_while_old_nodes_answer(&state).await?;
        // Before the code is written: one organization's backup that is not good stops the pass.
        let restores = self.keep_tenant_restores(dir, &mut state)?;
        let code = super::off_workers(|| crate::backup::code(dir, &key))?;
        for (hash, bytes) in code {
            self.disk().put_blob(&hash, &bytes)?;
        }
        let (apps, accounts) = self.seed_system(state, &restores, written_at).await?;
        info!(
            apps,
            accounts,
            "founded the cluster again from its system backup; restore each app from its own"
        );
        Ok(())
    }

    /// Put into `state` each organization's metadata, which only its own backup in `dir` holds, and
    /// keep in this node's store what else only that one does, until it is written back
    /// ([`Self::restore_tenant`]). Answers the groups of those kept.
    fn keep_tenant_restores(
        &self,
        dir: &Path,
        state: &mut SystemState,
    ) -> eyre::Result<Vec<GroupId>> {
        let (mut groups, mut written) = (Vec::new(), Vec::new());
        for (org, group) in state.tenant_groups.iter() {
            // An earlier try's, maybe of another backup.
            self.drop_tenant_restore(org)?;
            let subject = crate::backup::tenant_subject(org);
            let found =
                super::off_workers(|| founding_state(dir, &self.cluster_key, &subject, *group))?;
            written.push(found.as_ref().map(|(_, at)| *at));
            let Some((mut tenant, _)) = found else {
                continue;
            };
            if let (Some(own), Some(org)) = (
                tenant.orgs.records.get_mut(org),
                state.orgs.records.get_mut(org),
            ) {
                org.metadata = std::mem::take(&mut own.metadata);
            }
            let restore = TenantRestore::of(org, tenant);
            if restore.invites.is_empty() && restore.used_proofs.is_empty() {
                continue;
            }
            self.disk()
                .put_node_meta(&tenant_restore_row(org), &restore)?;
            groups.push(*group);
        }
        if !written.is_empty() {
            log_tenant_backups(&written, crate::types::now_secs());
        }
        Ok(groups)
    }

    /// Before tenant group `g` of `org`, which this node leads, is seeded: write back what this
    /// node keeps for it ([`Self::keep_tenant_restores`]), and keep it no longer once it applied.
    pub(super) async fn restore_tenant(
        &self,
        g: &Group<SystemMachine>,
        org: &str,
    ) -> eyre::Result<()> {
        let kept: Option<TenantRestore> = self.engine.get_node_meta(&tenant_restore_row(org))?;
        let Some(restore) = kept else {
            return Ok(());
        };
        #[cfg(feature = "testing")]
        crate::testing::founding_reached(&self.config.data_dir, "tenant restore").await?;
        for cmd in restore.cmds(org) {
            #[cfg(feature = "testing")]
            if let Some(pause) = crate::testing::TENANT_RESTORE.get(&self.config.data_dir) {
                tokio::time::sleep(pause).await;
            }
            let bytes = crate::system::encode_cmd(&cmd)?;
            let (_index, output) = g.write(bytes, super::system_write_deadline()).await?;
            let _null = crate::system::output(&output).map_err(|e| eyre::eyre!("{e}"))?;
        }
        self.drop_tenant_restore(org)
    }

    /// Keep no restore for `org`'s tenant group any longer.
    pub(super) fn drop_tenant_restore(&self, org: &str) -> eyre::Result<()> {
        let row = tenant_restore_row(org);
        if self.engine.get_node_meta::<TenantRestore>(&row)?.is_some() {
            self.disk().delete_node_meta(&row)?;
        }
        Ok(())
    }

    /// On the founder of a cluster founded again, as its system group's leader: put the state it
    /// restores in place, or what a pass before left of it. An operator's recovery comes with
    /// `POST /ops/recover`.
    pub(crate) async fn restore_system(&self, how: Founding) -> eyre::Result<()> {
        if !self.sys(is_being_founded) {
            return self.finish_seed().await;
        }
        match (how, &self.config.restore_from, &self.config.recover_from) {
            (Founding::Recovering, _, Some(_)) => Ok(()),
            (Founding::Recovering, ..) => eyre::bail!(
                "it waits for the operator's recovery file: start this node with --recover-from"
            ),
            (_, Some(dir), _) => self.refound(dir).await,
            _ => eyre::bail!(
                "it is being founded again from backups: start this node with --restore-from"
            ),
        }
    }

    /// The state's governance and operator key are this founder's: the
    /// node attests its governance, and the operator key is who may restore.
    fn check_same_deployment(&self, state: &SystemState) -> eyre::Result<()> {
        if state.governance.clone().unwrap_or_default() != self.config.governance {
            eyre::bail!(
                "the backed-up cluster was deployed with governance {:?}; start the founder with \
                 the same flags",
                state.governance.clone().unwrap_or_default()
            );
        }
        let operator = self.operator_key().map(|k| k.key);
        if state.fleet.operator_key.as_ref().map(|k| &k.key) != operator.as_ref() {
            eyre::bail!(
                "the backed-up cluster's operator key is {:?}; start the founder with that \
                 --operator-key",
                state.fleet.operator_key.as_ref().map(|k| &k.key)
            );
        }
        Ok(())
    }

    /// Which founding of the cluster this one is, as a backed-up log names it: the id drawn when it
    /// was founded again from its backups or recovery files, else its first founding's. Below the
    /// cluster version that brings ids it is the first one's. `None` until root's state is here.
    #[must_use]
    pub fn founding_id(&self) -> Option<String> {
        let feature = crate::system::cluster_version::Feature::ProvenHistory;
        self.sys(|s| {
            let again = s.founding_id.clone().filter(|_| s.cluster_brings(feature));
            (!crate::cluster_key::is_being_founded(s))
                .then(|| again.unwrap_or_else(|| crate::backup::first_founding(&self.cluster_key)))
        })
    }

    /// Seed the system group, which this founder is the only member of, with
    /// `state` made the state of this fleet (`system::refound`), and make
    /// that the only way the other nodes catch up. Answers how many apps and
    /// accounts it holds. This node founds the tenant groups `restores` alone:
    /// it holds what they take first ([`Self::keep_tenant_restores`]). `backup_at`: when `state`
    /// was backed up.
    async fn seed_system(
        &self,
        mut state: SystemState,
        restores: &[GroupId],
        backup_at: u64,
    ) -> eyre::Result<(usize, usize)> {
        let founders: Vec<NodeRecord> = self
            .config
            .peers
            .iter()
            .map(|(id, addr)| NodeRecord {
                id: *id,
                addr: addr.clone(),
                zone: String::new(),
                role: NodeRole::Replica,
                pool: String::new(),
                slots: 0,
            })
            .collect();
        let founding_id = hex::encode(calimero_identity::random::<16>());
        let founded = FoundedAgain {
            at: crate::types::now_secs(),
            backup_at,
        };
        let replicas = self.config.replicas;
        crate::system::refound(&mut state, &founders, replicas, founding_id, founded);
        #[cfg(feature = "testing")]
        crate::testing::found_with_sessions(&self.config.cluster, &mut state);
        for group in restores {
            let _placed = state.founding.insert(*group, vec![self.config.node_id]);
        }
        let counts = (state.apps.records.len(), state.accounts.records.len());
        let rows = state.to_rows()?;
        let _written = super::off_workers(|| {
            self.system.replace_state_rows(|put| {
                for (key, value) in rows {
                    put(calimero_log::PortableRow::Plain { key, value })?;
                }
                Ok(())
            })
        })?;
        self.finish_seed().await?;
        Ok(counts)
    }

    /// Hand the seeded state on to the nodes that join, then let them.
    async fn finish_seed(&self) -> eyre::Result<()> {
        #[cfg(feature = "testing")]
        crate::testing::founding_reached(&self.config.data_dir, "switched in").await?;
        self.system
            .hand_on_replaced(tokio::time::Instant::now() + SEED_WAIT)
            .await?;
        self.founded()
    }

    /// On the founder of a cluster founded again from a recovery disk
    /// (`--bootstrap --recover-from DIR`), while its system state is empty:
    /// open the operator's `system` file `system` in `DIR/operator/` and its
    /// `code` files with the keys the operator sent (its own: it holds them),
    /// put the code in this node's store, and seed the system group with the
    /// state as [`Self::refound`] does, after the same checks. Answers
    /// `{ apps, accounts, index }`.
    pub(crate) async fn recover_system(
        &self,
        system: (&str, &[u8; 32]),
        code: &[(String, [u8; 32])],
    ) -> Result<SystemRecovered, ApiError> {
        use crate::recovery_disk::{self as disk, Kind};
        use crate::system::BackupHolder;
        let refused =
            |e: eyre::Report| ApiError::bad_request("BAD_RECOVERY_FILE", &format!("{e:#}"));
        let Some(dir) = self.config.recover_from.clone() else {
            return Err(ApiError::new(
                409,
                "NOT_RECOVERING",
                "this node was not started with --bootstrap --recover-from",
            ));
        };
        let _one = self.restoring_system.lock().await;
        let restoring = self
            .founding()
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        if restoring != Some(Founding::Recovering) {
            return Err(ApiError::new(
                409,
                "NOT_RECOVERING",
                "this node does not wait for a recovery file: it was not founded with --bootstrap \
                 --recover-from, or its state is in place",
            ));
        }
        if !self.sys(is_being_founded) {
            return Err(ApiError::new(
                409,
                "NOT_RECOVERING",
                "this cluster's system state is not empty",
            ));
        }
        let at = disk::holder_dir(&dir, &BackupHolder::Operator);
        let (name, key) = system;
        let opened =
            super::off_workers(|| disk::read(&disk::path_in(&at, name)?)).map_err(refused)?;
        self.check_recovery_attestation(name, &opened.header)
            .await?;
        let h = &opened.header;
        if h.kind != Kind::System || h.holder != BackupHolder::Operator {
            return Err(refused(eyre::eyre!(
                "{name} is not the operator's system file"
            )));
        }
        if h.cluster != self.config.cluster {
            return Err(refused(eyre::eyre!(
                "{name} is cluster {}'s; start the founder with --cluster {}",
                h.cluster,
                h.cluster
            )));
        }
        let (index, written_at) = (h.index, h.written_at);
        let body = super::off_workers(|| opened.whole(key)).map_err(refused)?;
        let state: SystemState = serde_json::from_slice(&body)
            .map_err(|e| refused(eyre::eyre!("{name} holds no system state: {e}")))?;
        self.check_same_deployment(&state)
            .map_err(|e| ApiError::new(409, "OTHER_DEPLOYMENT", &format!("{e:#}")))?;
        self.refuse_while_old_nodes_answer(&state)
            .await
            .map_err(|e| ApiError::new(409, "OLD_CLUSTER_ANSWERS", &format!("{e:#}")))?;
        for (file, key) in code {
            let opened =
                super::off_workers(|| disk::read(&disk::path_in(&at, file)?)).map_err(refused)?;
            self.check_recovery_attestation(file, &opened.header)
                .await?;
            let Some(hash) = opened
                .header
                .hash
                .clone()
                .filter(|_| opened.header.kind == Kind::Code)
            else {
                return Err(refused(eyre::eyre!("{file} is not a code file")));
            };
            let bytes = super::off_workers(|| opened.whole(key)).map_err(refused)?;
            if hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes)) != hash {
                return Err(refused(eyre::eyre!(
                    "{file} does not hold the code it names"
                )));
            }
            self.disk()
                .put_blob(&hash, &bytes)
                .map_err(|e| ApiError::internal(&e.to_string()))?;
        }
        let (apps, accounts) = self
            .seed_system(state, &[], written_at)
            .await
            .map_err(|e| ApiError::unavailable(&format!("{e:#}")))?;
        info!(file = %name, index, apps, accounts, "founded the cluster again from its recovery disk; restore each app from its own file");
        Ok(SystemRecovered {
            apps: apps as u64,
            accounts: accounts as u64,
            index,
        })
    }

    /// A recovery file's header was written by attested hardware: its
    /// signing key is a node's receipt key, attested (`purpose=receipts`)
    /// under the policy this node holds its peers to. The signature itself
    /// was checked when the file was read; this is what makes it a node's.
    pub(crate) async fn check_recovery_attestation(
        &self,
        name: &str,
        header: &crate::recovery_disk::Header,
    ) -> Result<(), ApiError> {
        calimero_client::recovery::verify_attestation(header, &self.config.peer_policy())
            .await
            .map(|_governance| ())
            .map_err(|e| {
                ApiError::bad_request(
                    "UNATTESTED_RECOVERY_FILE",
                    &format!("{name} was not written by an attested node: {e:#}"),
                )
            })
    }

    /// Before a recovery file of `app_id` seeds its group: put every segment
    /// its files list, from beside it in `at`, into this node's store, each
    /// opened with the app's file key the recovery file carries and checked
    /// against its hash. Refused while a segment is missing or altered: the
    /// restored app could not read that file, and its replicas could not be
    /// handed it.
    pub(crate) fn load_recovery_segments(
        &self,
        at: &std::path::Path,
        app_id: &str,
        opened: &crate::recovery_disk::Opened,
        key: &[u8; 32],
    ) -> Result<(), ApiError> {
        use crate::node::recovery_disk::{open_segment, segment_file, segments_of_row};
        let bad = |e: eyre::Report| ApiError::bad_request("BAD_RECOVERY_FILE", &format!("{e:#}"));
        let mut segments = Vec::new();
        let meta = super::off_workers(|| {
            opened.app(key, |row| {
                segments.extend(segments_of_row(&row)?);
                Ok(())
            })
        })
        .map_err(bad)?;
        let decoded = Zeroizing::new(hex::decode(&meta.file_key).unwrap_or_default());
        let old = <[u8; 32]>::try_from(decoded.as_slice())
            .map(Zeroizing::new)
            .map_err(|_| bad(eyre::eyre!("the app file names no file key")))?;
        // Each segment is read from the recovery disk and stored here, off the async workers.
        let missing = super::off_workers(|| {
            let mut missing = 0_usize;
            for hash in segments {
                if self.engine.get_segment(&hash).ok().flatten().is_some() {
                    continue;
                }
                let sealed = std::fs::read(at.join(segment_file(app_id, &hash)));
                let Some(bytes) = sealed.ok().and_then(|s| open_segment(&old, &hash, &s)) else {
                    missing += 1;
                    continue;
                };
                self.disk()
                    .put_segment(&hash, &bytes)
                    .map_err(|e| ApiError::internal(&e.to_string()))?;
            }
            Ok::<_, ApiError>(missing)
        })?;
        if missing > 0 {
            return Err(ApiError::new(
                409,
                "RECOVERY_SEGMENTS_MISSING",
                &format!(
                    "{missing} segment(s) of {app_id}'s files are missing or altered on the recovery disk"
                ),
            ));
        }
        Ok(())
    }

    /// Keep code a recovery file holds in this node's store, its hash checked
    /// by the caller; the restore hands it to the other replicas.
    pub(crate) fn put_code(&self, hash: &str, bytes: &[u8]) -> Result<(), ApiError> {
        self.disk()
            .put_blob(hash, bytes)
            .map_err(|e| ApiError::internal(&e.to_string()))
    }

    /// Refuse while a replica node of the cluster backed up, at an address the
    /// new fleet does not reuse, answers as a node of this cluster.
    async fn refuse_while_old_nodes_answer(&self, state: &SystemState) -> eyre::Result<()> {
        let reused: BTreeSet<String> = self
            .config
            .peers
            .values()
            .map(|a| normalize_addr(a))
            .collect();
        for node in state.replica_nodes() {
            if reused.contains(&normalize_addr(&node.addr)) {
                continue;
            }
            let url = format!(
                "{}/attestation?nonce={}",
                node.addr.trim_end_matches('/'),
                hex::encode([0_u8; 32])
            );
            let answer = tokio::time::timeout(OLD_NODE_PROBE, async {
                self.http.get(&url).send().await?.json::<Value>().await
            })
            .await;
            if let Ok(Ok(doc)) = answer {
                if doc["cluster"].as_str() == Some(self.config.cluster.as_str()) {
                    eyre::bail!(
                        "node {} of the cluster backed up still answers at {}: stop every node \
                         of that cluster before founding it again",
                        node.id,
                        node.addr
                    );
                }
            }
        }
        Ok(())
    }

    /// `409` when `found` holds no app's state: it must never replace an app's.
    pub(crate) fn require_app_state(&self, found: &Found) -> Result<(), ApiError> {
        let key = &self.cluster_key;
        super::off_workers(|| holds_app(key, found.group, &found.snapshot_id, &found.path))
            .map_err(|e| ApiError::internal(&format!("{} was not read: {e:#}", found.name)))?
            .then_some(())
            .ok_or_else(|| ApiError::conflict(&format!("{} holds no app state", found.name)))
    }

    /// On the seed, once `RestoreApp` put `app_id` in `group`: seed the group
    /// from `found`, with `secrets` ([`Self::seed_with`]), and grow it to the app's replicas
    /// (see the module docs), under `moving`.
    pub(crate) async fn seed_restore(
        &self,
        app_id: &str,
        group: GroupId,
        found: &Found,
        moving: &MoveGuard,
        secrets: Option<SeedSecrets>,
    ) -> Result<AppRestored, ApiError> {
        self.require_app_state(found)?;
        let backup = RestoredFrom {
            name: Some(found.name.clone()),
            index: found.index,
            format: found.format(),
            merod: found.manifest.as_ref().map(|m| m.merod.clone()),
            release: found.manifest.as_ref().map(|m| m.release.clone()),
        };
        let (key, budget) = (self.cluster_key, self.seeded_event_budget());
        self.seed_with(
            (app_id, group),
            found.index,
            backup,
            moving,
            secrets,
            |g, secrets| {
                fill_rows(g, budget, secrets, |stage| {
                    let (id, rows) = (&found.snapshot_id, std::fs::File::open(&found.path)?);
                    calimero_log::read_snapshot_rows(&key, found.group, id, rows, stage)
                })
            },
        )
        .await
    }

    /// [`Self::seed_restore`] from what `fill` writes into the new group
    /// (answering how many rows), its state at `from_index` of the group it
    /// came from, with the secret values `secrets`, or those kept for the restore; `backup`
    /// names it in the answer. A group that an earlier try filled is not filled again, and a
    /// restore that one ended is answered as restored, with no rows; one that ended with the group
    /// never filled is `409 CONFLICT`.
    pub(crate) async fn seed_with(
        &self,
        (app_id, group): (&str, GroupId),
        from_index: u64,
        backup: RestoredFrom,
        moving: &MoveGuard,
        secrets: Option<SeedSecrets>,
        fill: impl FnOnce(&Group<AppMachine>, &SeedSecrets) -> eyre::Result<u64>,
    ) -> Result<AppRestored, ApiError> {
        debug_assert_eq!(moving.app(), app_id, "the guard is another app's");
        let _seeding = self.seeding.begin(app_id);
        let _caught_up = self.sys_fresh().await;
        let app = self
            .sys_until(|s| {
                s.apps
                    .records
                    .get(app_id)
                    .filter(|a| a.group == group)
                    .cloned()
            })
            .await
            .ok_or_else(|| ApiError::unavailable("the restore is not in the directory yet"))?;
        let restored = |g: &Group<AppMachine>, rows, secrets_as_of| AppRestored {
            app: app_id.to_owned(),
            group,
            rows,
            backup,
            status: g.status(),
            use_backup_secrets: false,
            secrets_as_of,
        };
        if app.restore.is_none() {
            let g = self.app_group(group).ok_or_else(|| {
                ApiError::unavailable("the restore ended, and the app's replicas moved since")
            })?;
            require_filled(&g)?;
            return Ok(restored(&g, 0, app.secrets_as_of));
        }
        self.read_secrets_again(&app).await?;
        let g = self
            .ensure_app_group(&app)
            .await
            .map_err(|e| ApiError::internal(&format!("cannot start the new group: {e:#}")))?;
        let deadline = tokio::time::Instant::now() + SEED_WAIT;
        while !g.status().is_leader {
            if tokio::time::Instant::now() >= deadline {
                return Err(ApiError::unavailable(
                    "the new group did not elect its seed",
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let rows = if g.read_local(|m, _| m.state.bundle.is_some()) {
            let (now, _org) = Box::pin(self.app_now(app_id, &[])).await?;
            if now.group != group || now.restore.is_none() {
                require_filled(&g)?;
                return Ok(restored(&g, 0, now.secrets_as_of));
            }
            0
        } else {
            #[cfg(feature = "testing")]
            tokio::select! {
                biased;
                () = crate::testing::seed_held(&self.config.data_dir) => {}
                () = self.stopping.cancelled() => {
                    return Err(ApiError::unavailable("the node is shutting down"));
                }
            }
            let secrets = secrets.map_or_else(|| self.kept_secrets(&app), Ok)?;
            super::off_workers(|| fill(&g, &secrets))
                .map_err(|e| ApiError::internal(&format!("cannot seed the new group: {e:#}")))?
        };
        let unsure = self.unsure_since(&app);
        let index = self.end_seeding(&app, &g, from_index, moving).await?;
        info!(app = %app_id, group, index, rows, from_index, "restored an app from its backup");
        Ok(restored(&g, rows, unsure))
    }

    /// Steps 3 to 6 of a restore (see the module docs), on the seed leading `g`, which holds
    /// the backup's state at `from_index`: mark the restore, snapshot and purge through the
    /// mark, add the other replicas and record the end. Taken again from the start, each step
    /// keeps what an earlier try did. Answers the mark's index. `moving` is the app's guard:
    /// no move changes the voters or the record meanwhile.
    async fn end_seeding(
        &self,
        app: &AppRecord,
        g: &Group<AppMachine>,
        from_index: u64,
        moving: &MoveGuard,
    ) -> Result<u64, ApiError> {
        debug_assert_eq!(moving.app(), app.app_id, "the guard is another app's");
        #[cfg(feature = "testing")]
        if crate::testing::seed_end_cut(&self.config.data_dir) {
            return Err(ApiError::unavailable("the restore was cut before its end"));
        }
        let marker = crate::component::encode_entry(&ComponentCmd::Restored { from_index });
        // Bounded: on a resumed restore whose group already has more voters, the mark waits on
        // them, and a try that hung kept the restore marked as trying, never taken up again.
        let (index, _out) = g
            .write(marker, tokio::time::Instant::now() + SEED_WAIT)
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))?;
        let unavailable = |e: eyre::Report| ApiError::unavailable(&format!("{e:#}"));
        g.snapshot_through(index, SEED_WAIT)
            .await
            .map_err(unavailable)?;
        g.purge_log_through(index, SEED_WAIT)
            .await
            .map_err(unavailable)?;
        g.hand_on_replaced(tokio::time::Instant::now() + SEED_WAIT)
            .await
            .map_err(unavailable)?;
        self.grow_restored(app, g).await?;
        let _ok = self
            .sys_write(&SystemCmd::FinishRestore {
                app_id: app.app_id.clone(),
                group: app.group,
                secrets_confirmed: (app.restore.as_ref())
                    .is_some_and(|r| r.secrets_as_of.is_some())
                    && self.unsure_since(app).is_none(),
            })
            .await?;
        // Else the sweep drops them: the app is restored.
        let _dropped = self.forget_ended_secrets(app);
        Ok(index)
    }

    /// Whether `app_id` is still under its restore into `group`, by a confirmed read of its record:
    /// root's copy may show a restore that has ended. `503` where nothing confirms it.
    pub(crate) async fn still_restoring(
        &self,
        app_id: &str,
        group: GroupId,
    ) -> Result<bool, ApiError> {
        let (now, _org) = Box::pin(self.app_now(app_id, &[])).await?;
        Ok(now.group == group && now.restore.is_some())
    }

    /// From `Node::reconcile`, for `app`, under restore, whose new group `g` this node hosts:
    /// once the restore has stopped for [`RESUME_AFTER`] (a try that failed, a seed that
    /// restarted), take it up again in a task of its own, while this node leads `g`. A group
    /// that holds the backup's state ends its seeding; on the seed, one that does not is
    /// seeded from the backup the restore logged ([`Self::logged_backup`]). While a move or
    /// another try holds the app, a later pass takes it up.
    pub(crate) fn resume_restore(&self, app: &AppRecord, g: &Arc<Group<AppMachine>>) {
        #[cfg(feature = "testing")]
        let after =
            (crate::testing::RESTORE_RESUME.get(&self.config.data_dir)).unwrap_or(RESUME_AFTER);
        #[cfg(not(feature = "testing"))]
        let after = RESUME_AFTER;
        if !(self.seeding).due(&app.app_id, g.status().is_leader, after) {
            return;
        }
        let Some(me) = self.shared() else {
            return;
        };
        let Some(moving) = me.begin_move(&app.app_id) else {
            return;
        };
        let (app_id, g) = (app.app_id.clone(), Arc::clone(g));
        self.spawn_until_stopped(async move {
            match me.resume_restore_here(&app_id, &g, &moving).await {
                Ok(()) => {
                    info!(app = %app_id, group = g.id(), "ended a restore that had stopped")
                }
                Err(e) => warn!(
                    app = %app_id,
                    group = g.id(),
                    status = e.status,
                    code = %e.code,
                    "a restore that had stopped did not end; it is taken up again later. Where this \
                     node does not hold the app's present secret values, restore the app with \
                     useBackupSecrets"
                ),
            }
        });
    }

    /// One try at ending `app`'s restore now, as [`Self::resume_restore`] makes it. Tests only.
    #[cfg(feature = "testing")]
    pub async fn resume_restore_now(self: &Arc<Self>, app: &str) -> Result<(), ApiError> {
        let (Some(g), Some(moving)) = (self.hosted_even_empty(app), self.begin_move(app)) else {
            return Err(ApiError::unavailable("not hosted here, or held"));
        };
        self.resume_restore_here(app, &g, &moving).await
    }

    async fn resume_restore_here(
        &self,
        app_id: &str,
        g: &Group<AppMachine>,
        moving: &MoveGuard,
    ) -> Result<(), ApiError> {
        // The record as of now, not as of before the guard.
        super::require_caught_up(self.sys_fresh().await)?;
        let app = self
            .sys(|s| s.apps.records.get(app_id).cloned())
            .filter(|a| a.group == g.id() && a.restore.is_some())
            .ok_or_else(|| ApiError::conflict("no restore into this group is under way"))?;
        // One voter may be the node a move chose alone: growing the group would undo it.
        if app.moving.is_some() && g.status().voters.len() == 1 {
            return Err(ApiError::conflict(
                "a move of the app is under way; it ends when it is sent again",
            ));
        }
        let source = app.restore.as_ref().and_then(|r| r.source.clone());
        if g.read_local(|m, _| m.state.bundle.is_some()) {
            let _seeding = self.seeding.begin(&app.app_id);
            if !self.still_restoring(&app.app_id, app.group).await? {
                return Ok(()); // another try ended it
            }
            let from_index = source.map_or(0, |s| s.index);
            return self
                .end_seeding(&app, g, from_index, moving)
                .await
                .map(|_index| ());
        }
        let seed = app.restore.as_ref().and_then(|r| r.seed);
        let source = source
            .filter(|_| seed == Some(self.config.node_id))
            .ok_or_else(|| {
                ApiError::conflict("the restore's group holds no state to end it with here")
            })?;
        let filled = self.fill_again(&app, &source, moving).await;
        if filled.is_err() {
            self.forget_check(&source.sha256);
        }
        filled
    }

    /// Fill `app`'s new group from the state `source` that its restore logged.
    async fn fill_again(
        &self,
        app: &AppRecord,
        source: &crate::types::RestoreSource,
        moving: &MoveGuard,
    ) -> Result<(), ApiError> {
        let found = self.logged_backup(app, source).ok_or_else(|| {
            ApiError::conflict(
                "this node no longer holds the backup the restore logged; send the restore again",
            )
        })?;
        let _seeding = self.seeding.begin(&app.app_id);
        self.fetch_backup_segments(&app.app_id, &found).await?;
        self.seed_restore(&app.app_id, app.group, &found, moving, None)
            .await
            .map(|_restored| ())
    }

    /// The backup a restore of `app` logged as its `source`, while this node holds that very file:
    /// in one of [`Self::backup_dirs`], among its restore points, the states it kept before an undo
    /// or those it built.
    pub(crate) fn logged_backup(&self, app: &AppRecord, source: &RestoreSource) -> Option<Found> {
        let mut dirs = self.backup_dirs(app);
        dirs.extend([
            self.restore_points_dir(),
            self.kept_states_dir(),
            self.built_dir(),
        ]);
        super::off_workers(|| {
            dirs.iter().find_map(|dir| {
                crate::backup::find(dir, &self.cluster_key, &app.app_id, &source.name)
                    .ok()
                    .filter(|f| f.sha256 == source.sha256)
            })
        })
    }

    /// Where this node looks for `app`'s backups, the first that holds one: its own, then the
    /// ones it was founded from (`--restore-from`), which come first for an app that waits for its
    /// backup.
    pub(crate) fn backup_dirs(&self, app: &AppRecord) -> Vec<PathBuf> {
        let (own, from) = (&self.config.backup_dir, &self.config.restore_from);
        let mut dirs: Vec<PathBuf> = own.iter().chain(from).cloned().collect();
        if app.restore.as_ref().is_some_and(|r| r.awaits_backup()) {
            dirs.reverse();
        }
        dirs
    }

    /// `app_id`'s own directory in each of [`Self::backup_dirs`], this node's own first.
    fn dirs_beside(&self, app_id: &str) -> Vec<PathBuf> {
        let dirs = (self.config.backup_dir.iter()).chain(&self.config.restore_from);
        dirs.map(|dir| dir.join(app_id)).collect()
    }

    /// Where the bytes of the files that `found` lists may lie: beside the app's backups, beside
    /// `found`, then, for a state built here, with the uploaded backups that were brought back.
    fn segment_dirs(&self, app_id: &str, found: &Found) -> Vec<PathBuf> {
        let mut dirs = self.dirs_beside(app_id);
        dirs.extend(found.path.parent().map(PathBuf::from));
        let own =
            (self.config.backup_dir.as_ref()).filter(|_| found.path.starts_with(self.built_dir()));
        dirs.extend(
            own.into_iter()
                .flat_map(|dir| crate::backup::brought_back::app_dirs(dir, app_id)),
        );
        dirs
    }

    /// Refuses a restore from the file `from` before anything changes, where this node, its seed, has
    /// no room for the state in it.
    pub(crate) fn require_room_for(&self, from: &Path) -> Result<(), ApiError> {
        let free = super::off_workers(|| super::backup_files::bytes_free(&self.config.data_dir));
        let need = std::fs::metadata(from).map_or(0, |m| m.len().saturating_mul(RESTORE_TAKES));
        if free.is_none_or(|free| need <= free) {
            return Ok(());
        }
        Err(ApiError::new(
            409,
            "NO_DISK_SPACE",
            &format!(
                "the restored state needs about {} MiB on this node's data disk, and {} MiB are \
                 free, so nothing was changed; free some, or restore on another node",
                need.div_ceil(1 << 20),
                free.unwrap_or_default() >> 20
            ),
        ))
    }

    /// The segments of the files the state `found` lists that lie neither in this node's store nor
    /// beside the app's backups, by their names there. The caller gives it a thread.
    pub(super) fn segments_not_here(
        &self,
        app_id: &str,
        found: &Found,
        go_on: impl Fn() -> Result<(), ApiError>,
    ) -> Result<Vec<String>, ApiError> {
        let file_key = crate::backup::file_key(&self.cluster_key, app_id);
        let beside = self.segment_dirs(app_id, found);
        let files = self.files_of_backup(found)?;
        let all: std::collections::BTreeSet<&String> = files.iter().flatten().collect();
        let here = |hash: &str| {
            self.engine.has_segment(hash).unwrap_or(false)
                || (beside.iter())
                    .any(|dir| crate::backup::kept_segment(dir, &file_key, hash).is_some())
        };
        let mut missing = Vec::new();
        for hash in all {
            go_on()?;
            if !here(hash) {
                missing.push(crate::backup::segment_name(&file_key, hash));
            }
        }
        missing.sort();
        Ok(missing)
    }

    /// Before a restore from `found` is logged: put every segment the backup's files list
    /// into this node's store: from here, from beside the backup, or from the nodes hosting the app's
    /// current group, which serve a segment only while a group they host lists it. Refused
    /// `409 RECOVERY_SEGMENTS_MISSING`, before anything changes, while one is not to be had:
    /// the seed could not hand it to the other replicas, and the restore would stop with the
    /// app answering `409 APP_RESTORING`.
    pub(crate) async fn fetch_backup_segments(
        &self,
        app_id: &str,
        found: &Found,
    ) -> Result<(), ApiError> {
        let files = self.files_of_backup(found)?;
        let looked = self.files_missing(app_id, found, &files, Look::Read).await;
        let missing = looked.segments;
        if missing.is_empty() {
            return Ok(());
        }
        let listed: HashSet<&String> = files.iter().flatten().collect();
        if looked.unkept {
            return Err(ApiError::new(
                409,
                "RECOVERY_SEGMENTS_MISSING",
                "a segment of the backup's files could not be stored on this node, so nothing was \
                 changed; try again once its disk takes writes",
            ));
        }
        if looked.silent > 0 {
            return Err(ApiError::new(
                409,
                "RECOVERY_SEGMENTS_MISSING",
                &format!(
                    "{} of the {} segment(s) of the backup's files are not here yet, and {} node(s) \
                     gave no usable answer, so nothing was changed; try again",
                    missing.len(),
                    listed.len(),
                    looked.silent
                ),
            ));
        }
        let key = self.cluster_key;
        let file_key = crate::backup::file_key(&key, app_id);
        let mut named: Vec<String> = (missing.iter())
            .map(|hash| crate::backup::segment_name(&file_key, &hash.to_string()))
            .collect();
        named.sort();
        named.truncate(MISSING_NAMED);
        // The backups to take instead of a state built here lie where it was built from.
        let app_dirs = if found.path.starts_with(self.built_dir()) {
            self.dirs_beside(app_id)
        } else {
            found.path.parent().map(PathBuf::from).into_iter().collect()
        };
        let instead = app_dirs.iter().find_map(|dir| {
            let mut near = found.clone();
            near.path = dir.join(&found.name);
            self.complete_instead(app_id, &near, &missing)
        });
        let unread: Vec<String> = super::off_workers(|| {
            let dirs = app_dirs.iter().filter_map(|dir| dir.parent());
            dirs.flat_map(|dir| crate::backup::unread_after(dir, &key, app_id, found))
                .collect()
        });
        let offer = instead.as_ref().map_or_else(
            || "no complete backup was found near it in this directory".to_owned(),
            |name| format!("the nearest complete backup is {name}"),
        );
        let newer = unread.last().map_or_else(String::new, |name| {
            format!(
                "; {} newer backup(s) do not read on this release, the newest is {name}",
                unread.len()
            )
        });
        Err(ApiError::new(
            409,
            "RECOVERY_SEGMENTS_MISSING",
            &format!(
                "{} of the {} segment(s) of the backup's files are neither in the backup \
                 directory nor on a node that serves them, so nothing was changed; missing in \
                 {app_id}/{}: {}; {offer}{newer}",
                missing.len(),
                listed.len(),
                crate::backup::SEGMENTS,
                named.join(", "),
            ),
        )
        .with_details(serde_json::json!({
            "completeBackup": instead, "unreadBackups": unread, "missingSegments": named,
        })))
    }

    /// The segments of each file `found`'s state lists.
    pub(super) fn files_of_backup(&self, found: &Found) -> Result<Vec<Vec<String>>, ApiError> {
        use crate::node::recovery_disk::segments_of_row;
        let key = self.cluster_key;
        super::off_workers(|| {
            let mut files = Vec::new();
            calimero_log::read_snapshot_rows(
                &key,
                found.group,
                &found.snapshot_id,
                std::fs::File::open(&found.path)?,
                |row| {
                    let segments = segments_of_row(&row)?;
                    for hash in &segments {
                        let _checked = SegmentHash::try_from(hash.clone())?;
                    }
                    if !segments.is_empty() {
                        files.push(segments);
                    }
                    Ok(())
                },
            )
            .map(|()| files)
        })
        .map_err(|e| {
            ApiError::bad_request(
                "BAD_BACKUP",
                &format!("the backup's files do not read: {e:#}"),
            )
        })
    }

    /// What of `files`, which `found`'s state lists, lacks a segment here once each one missing was
    /// looked for beside `found` and beside the app's backups, then asked of the other nodes,
    /// `app_id`'s replicas first, and what was found was kept. Only one that says so lacks a
    /// segment; one that takes longer than [`Look::answer_wait`] once is asked for no more.
    pub(super) async fn files_missing(
        &self,
        app_id: &str,
        found: &Found,
        files: &[Vec<String>],
        look: Look<'_>,
    ) -> Missing {
        let wait = look.answer_wait();
        #[cfg(feature = "testing")]
        let wait = (crate::testing::SEGMENT_WAIT.get(&self.config.data_dir)).unwrap_or(wait);
        let file_key = crate::backup::file_key(&self.cluster_key, app_id);
        let beside = self.segment_dirs(app_id, found);
        let app = self.sys(|s| s.apps.records.get(app_id).cloned());
        let mut peers = app.map_or_else(Vec::new, |app| self.other_replicas(&app));
        for addr in self.other_nodes() {
            if !peers.contains(&addr) {
                peers.push(addr);
            }
        }
        let (mut silent, mut slow) = (HashSet::new(), HashSet::new());
        let mut unkept = false;
        let mut held: HashMap<&String, bool> = HashMap::new();
        for hash in files.iter().flatten() {
            if held.contains_key(hash) {
                continue;
            }
            let listed = || super::off_workers(|| self.engine.has_segment(hash).unwrap_or(false));
            let reads = || self.local_segment(hash).is_some();
            let mut here = match look {
                Look::Listed => listed(),
                Look::Checked(read) if noted(read).contains(hash) => listed(),
                Look::Checked(_) | Look::Read => reads(),
            };
            if !here {
                let kept = super::off_workers(|| {
                    (beside.iter())
                        .find_map(|dir| crate::backup::kept_segment(dir, &file_key, hash))
                });
                if let Some(bytes) = kept {
                    here = self.keep_segment(hash, bytes).await.is_ok();
                    unkept = !here;
                }
            }
            for peer in &peers {
                if here || unkept {
                    break;
                }
                if slow.contains(peer) {
                    continue;
                }
                match tokio::time::timeout(wait, self.ask_segment(peer, hash)).await {
                    Ok(Ok(Some(bytes))) => {
                        here = self.keep_segment(hash, bytes).await.is_ok();
                        unkept = !here;
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(_)) => {
                        let _new = silent.insert(peer);
                    }
                    Err(_) => {
                        let _new = (silent.insert(peer), slow.insert(peer));
                    }
                }
            }
            let _new = held.insert(hash, here);
            if let (Look::Checked(read), true) = (look, here) {
                let _new = noted(read).insert(hash.clone());
            }
            let lost = matches!(look, Look::Checked(_)) && !here && silent.is_empty();
            if lost || unkept {
                break;
            }
            // Reading waits for nothing: the node's other work goes on in between.
            tokio::task::yield_now().await;
        }
        let lacks = |file: &&Vec<String>| file.iter().any(|hash| held.get(hash) != Some(&true));
        Missing {
            files: files.iter().filter(lacks).count(),
            segments: (files.iter().flatten())
                .filter(|hash| held.get(hash) != Some(&true))
                .filter_map(|hash| SegmentHash::parse(hash))
                .collect(),
            silent: silent.len(),
            unkept,
        }
    }

    /// Seed `group` of `app_id` from the backup `name` in this node's `--backup-dir`, with that
    /// backup's secret values, as one more try after the restore's own. Tests only.
    #[cfg(feature = "testing")]
    pub async fn seed_again(
        self: &Arc<Self>,
        app_id: &str,
        group: GroupId,
        name: &str,
    ) -> Result<AppRestored, ApiError> {
        let dir = (self.config.backup_dir.as_ref())
            .ok_or_else(|| ApiError::internal("this node has no backup directory"))?;
        let found = crate::backup::find(dir, &self.cluster_key, app_id, name)
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        let moving = loop {
            if let Some(moving) = self.begin_move(app_id) {
                break moving;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let own = Some(SeedSecrets::Backup { gone: false });
        self.seed_restore(app_id, group, &found, &moving, own).await
    }

    /// While the seed votes alone in the restored app's new group, add the app's other replicas
    /// from its snapshot and make every replica a voter. A group with more voters keeps them,
    /// and a change of them that stopped half way is completed.
    async fn grow_restored(&self, app: &AppRecord, g: &Group<AppMachine>) -> Result<(), ApiError> {
        let voters = g.status().voters;
        // An earlier try or a move chose them. The record may name more: nodes a move voted out,
        // which drop their copies at its last write.
        if voters.len() > 1 {
            return g
                .change_voters(
                    voters.into_iter().collect(),
                    tokio::time::Instant::now() + SEED_WAIT,
                )
                .await
                .map_err(|e| ApiError::unavailable(&e.to_string()));
        }
        let others: Vec<(NodeId, String)> = self.sys(|s| {
            app.replicas
                .iter()
                .filter(|id| !voters.contains(id))
                .filter_map(|id| s.fleet.nodes.get(id).map(|n| (*id, n.addr.clone())))
                .collect()
        });
        let handed = self
            .hand_over_bytes(
                app,
                g,
                &others,
                &std::collections::HashSet::new(),
                Duration::ZERO,
            )
            .await?;
        for (id, addr) in &others {
            match g
                .add_learner(*id, addr.clone(), tokio::time::Instant::now() + JOIN_WAIT)
                .await
            {
                Ok(()) => {}
                Err(WriteError::TimedOut { .. }) => {
                    return Err(ApiError::unavailable(&format!(
                        "replica {id} did not catch up with the restored group within {JOIN_WAIT:?}"
                    )))
                }
                Err(e) => {
                    return Err(ApiError::unavailable(&format!(
                        "replica {id} could not join the restored group: {e}"
                    )))
                }
            }
        }
        // A timer may have written a file since the first hand-over.
        let (held, _, until) = hold_with_files_on(self, app, g, &others, &handed).await?;
        // Bounded: a replica that died between its catch-up and this change left the joint
        // config unable to commit, and the try (and its `trying` mark) waited for good.
        g.change_voters_held(held, app.replicas.iter().copied().collect(), until)
            .await
            .map(drop)
            .map_err(|e| ApiError::unavailable(&e.to_string()))
    }
}

/// What `POST /ops/recover` answers: the apps and accounts the system state was founded with
/// again, and the index of the `system` file it came from.
#[derive(Debug, Serialize, Deserialize)]
pub struct SystemRecovered {
    apps: u64,
    accounts: u64,
    index: u64,
}

/// An app restored from a backup or a recovery file: its new group, the rows seeded, the
/// backup it came from and the group's status once every replica holds it.
#[derive(Debug, Serialize, Deserialize)]
pub struct AppRestored {
    pub(crate) app: String,
    pub(crate) group: u64,
    pub(crate) rows: u64,
    pub(crate) backup: RestoredFrom,
    pub(crate) status: calimero_log::Status,
    /// The caller chose the backup's secret values.
    #[serde(
        rename = "useBackupSecrets",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub(crate) use_backup_secrets: bool,
    /// [`AppRecord::secrets_as_of`].
    #[serde(
        rename = "secretsAsOf",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) secrets_as_of: Option<u64>,
}

/// The backup an app was restored from: its file name, the app log's index it holds, its
/// format, and the merod and release that wrote it (`null`: not recorded).
#[derive(Debug, Serialize, Deserialize)]
pub struct RestoredFrom {
    pub name: Option<String>,
    pub index: u64,
    pub format: u32,
    pub merod: Option<String>,
    pub release: Option<String>,
}

#[cfg(test)]
mod unsharded_tests {
    use super::*;

    /// A stopped restore is due once this node led its group for the whole wait: one that lost
    /// the lead and leads again waits anew, and a try under way stays one.
    #[test]
    fn a_restore_waits_anew_each_time_its_node_leads() {
        let seeding = Seeding::default();
        let due = |leads| seeding.due("app", leads, Duration::ZERO);
        assert!(!due(true), "first seen");
        assert!(!due(false), "another node leads");
        assert!(!due(true), "leads again");
        assert!(due(true), "led for the whole wait");

        let trying = seeding.begin("app");
        assert!(!due(false) && !due(true), "a try runs");
        assert!(!due(true), "it still does");
        drop(trying);
        assert!(due(true));
    }

    /// A system backup from before the sharded system group (an organization no tenant group
    /// holds) is refused, naming the cutover; one where every organization has its group is
    /// read.
    #[test]
    fn a_system_backup_from_before_the_sharded_system_group_is_refused() {
        let mut state = SystemState::default();
        let org: crate::types::Org = serde_json::from_value(serde_json::json!({
            "orgId": "acme", "name": "Acme", "members": {}, "teams": {},
        }))
        .unwrap();
        let _prev = state.orgs.records.insert("acme".into(), org);
        let e = refuse_unsharded(&state).unwrap_err();
        assert!(e.to_string().contains("1.0.0-rc.40"), "{e}");
        let _prev = state.tenant_groups.insert("acme".into(), 1 << 32);
        refuse_unsharded(&state).unwrap();
    }
}

#[cfg(test)]
mod tenant_restore_tests {
    use super::*;

    fn restore(invites: usize, proofs: usize) -> TenantRestore {
        let invite: Invite = serde_json::from_value(serde_json::json!({
            "org": "acme", "role": "member", "expiresAt": 1, "usesLeft": 1,
            "teams": vec!["t".repeat(64); crate::system::MAX_TEAM_BATCH],
        }))
        .unwrap();
        TenantRestore {
            invites: (0..invites)
                .map(|i| (format!("{i:064}"), invite.clone()))
                .collect(),
            used_proofs: (0..proofs).map(|i| format!("{i:064}")).collect(),
            operator_time: 7,
        }
    }

    /// However much an organization had, it is written back whole, in entries the log takes.
    #[test]
    fn a_large_restore_is_written_in_entries_the_log_takes() {
        let whole = restore(1000, 20_000);
        let (mut invites, mut proofs) = (Vec::new(), Vec::new());
        for cmd in whole.cmds("acme") {
            assert!(
                crate::system::encode_cmd(&cmd).unwrap().len() <= calimero_log::MAX_ENTRY_BYTES
            );
            let SystemCmd::RestoreTenant {
                org,
                invites: i,
                used_proofs: p,
                operator_time,
            } = cmd
            else {
                panic!("{cmd:?}");
            };
            assert_eq!((org.as_str(), operator_time), ("acme", 7));
            invites.extend(i.into_iter().map(|(key, _)| key));
            proofs.extend(p);
        }
        assert!(invites.iter().eq(whole.invites.iter().map(|(key, _)| key)));
        assert_eq!(proofs, whole.used_proofs);
        assert!(restore(0, 0).cmds("acme").is_empty());
    }
}

#[cfg(test)]
#[cfg(unix)]
mod founding_tests {
    use std::os::unix::fs::{symlink, PermissionsExt as _};
    use std::path::{Path, PathBuf};

    use calimero_log::StateDigest;

    use super::*;
    use crate::backup::copy::{self, CopyManifest};
    use crate::backup::pack::History;
    use crate::backup::SYSTEM;
    use crate::log_safe::tests::logged;

    const KEY: [u8; 32] = [7; 32];
    const GROUP: u64 = 5;

    /// A directory with one good backup of `subject`, written by merod `merod`, and its file.
    fn backed_up(subject: &str, merod: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = back_up(dir.path(), subject, merod, 9);
        (dir, file)
    }

    /// The newest backup of `subject` in `dir`, once it has one at `index` by merod `merod`.
    fn back_up(dir: &Path, subject: &str, merod: &str, index: u64) -> PathBuf {
        let source = dir.join("source");
        let id = &format!("{index}-1-a");
        let rows = SystemState::default().to_rows().unwrap();
        calimero_log::write_snapshot_file(&KEY, GROUP, id, &source, &rows).unwrap();
        let manifest = crate::backup::Manifest {
            format: crate::backup::FORMAT,
            merod: merod.to_owned(),
            release: "test".to_owned(),
            app: subject.to_owned(),
            group: GROUP,
            index,
            snapshot_id: id.to_owned(),
            sha256: String::new(),
            written_at: index,
            node: 1,
        };
        assert!(crate::backup::write(dir, &KEY, &source, &manifest).unwrap());
        let found = crate::backup::find_newest(dir, &KEY, subject, |g, _| g == GROUP);
        found.unwrap().path
    }

    #[test]
    fn a_founding_says_which_organizations_have_an_old_backup_or_none() {
        let ((), log) = logged(|| log_tenant_backups(&[Some(900), None, Some(400)], 1000));
        for part in [
            "organizations=3",
            "without_backup=1",
            "oldest_backup_secs=600",
        ] {
            assert!(log.contains(part), "{part}: {log}");
        }
    }

    fn found(dir: &Path, subject: &str) -> eyre::Result<Option<(SystemState, u64)>> {
        founding_state(dir, &KEY, subject, GROUP)
    }

    /// The full copy at `index` of a system state on `version`, whose manifest is as `edit` left it.
    fn copied(
        dir: &Path,
        index: u64,
        version: &str,
        edit: impl FnOnce(&mut CopyManifest),
    ) -> PathBuf {
        let mut state = SystemState::default();
        *state.cluster_version = Some(version.to_owned());
        let rows = state.to_rows().unwrap();
        let digest =
            |d: StateDigest, (k, v): &(Vec<u8>, Vec<u8>)| d.plus(StateDigest::of_row(k, v));
        let mut manifest = CopyManifest {
            format: COPY_FORMAT,
            merod: crate::RELEASE_VERSION.to_owned(),
            release: "test".to_owned(),
            node: 1,
            of: History {
                app: SYSTEM.to_owned(),
                group: GROUP,
                founding: "f".to_owned(),
            },
            last: calimero_log::testing::entry(1, index, None).log_id,
            digest: rows.iter().fold(StateDigest::default(), digest),
            digest_version: calimero_log::DIGEST_VERSION,
            state_bytes: 0,
            state_rows: 0,
            at: index,
            guessed: true,
            confirmed_at: None,
            file_bytes: 0,
            sha256: String::new(),
            needed_to_read: Vec::new(),
        };
        edit(&mut manifest);
        let app_dir = dir.join(&manifest.of.app);
        let name = copy::write(dir, &KEY, manifest, |out| {
            rows.iter().try_for_each(|(k, v)| out.row(k, v))
        });
        app_dir.join(name.unwrap())
    }

    /// A directory of a cluster rolled forward holds snapshot files, then full copies.
    #[test]
    fn a_founding_takes_the_newest_of_snapshot_files_and_full_copies() {
        let (dir, _file) = backed_up(SYSTEM, crate::RELEASE_VERSION);
        let dir = dir.path();
        let version = || {
            let (state, at) = found(dir, SYSTEM).unwrap().unwrap();
            (state.cluster_version.clone(), at)
        };
        assert_eq!(version(), (None, 9));
        let copy = copied(dir, 10, "1.0.19", |_| {});
        assert_eq!(version(), (Some("1.0.19".to_owned()), 10));
        let _file = back_up(dir, SYSTEM, crate::RELEASE_VERSION, 11);
        assert_eq!(version(), (None, 11));

        let last = copied(dir, 12, "1.0.19", |_| {});
        std::fs::copy(copy, &last).unwrap();
        let name = last.file_name().unwrap().to_str().unwrap();
        stops(dir, SYSTEM, "BAD_BACKUP", name);
    }

    #[test]
    fn a_full_copy_a_newer_release_wrote_stops_a_founding() {
        // What this release does not know of it is no damage.
        for needs in [vec![], vec!["later".to_owned()]] {
            let dir = tempfile::tempdir().unwrap();
            let file = copied(dir.path(), 9, "1.0.19", |m| {
                m.merod = "99.0.0".to_owned();
                m.needed_to_read = needs;
            });
            let name = file.file_name().unwrap().to_str().unwrap();
            stops(dir.path(), SYSTEM, "BACKUP_FROM_NEWER_RELEASE", name);
        }
    }

    /// Only the system group's backup is ever a full copy: another's is not taken for a backup.
    #[test]
    fn a_full_copy_of_another_group_is_no_backup_to_found_from() {
        let dir = tempfile::tempdir().unwrap();
        let file = copied(dir.path(), 9, "1.0.19", |m| {
            m.of.app = "tenant-a".to_owned();
        });
        let name = file.file_name().unwrap().to_str().unwrap();
        stops(dir.path(), "tenant-a", "UNKNOWN_BACKUP_FORMAT", name);
    }

    /// `subject`'s backup is there, so a founding stops at it with `code`, naming `file`.
    fn stops(dir: &Path, subject: &str, code: &str, file: &str) {
        let e = format!("{:#}", found(dir, subject).expect_err("stops"));
        assert!(e.starts_with(code), "{e}");
        assert!(e.contains(file), "{file}: {e}");
    }

    #[test]
    fn only_a_group_never_backed_up_is_founded_without_its_backup() {
        let (dir, _file) = backed_up("tenant-a", crate::RELEASE_VERSION);
        assert!(found(dir.path(), "tenant-a").unwrap().is_some());
        let other_group = founding_state(dir.path(), &KEY, "tenant-a", GROUP + 1);
        assert!(other_group.unwrap().is_none());
        std::fs::create_dir(dir.path().join("tenant-acme")).unwrap();
        assert!(found(dir.path(), "tenant-acme").unwrap().is_none());
        let (none, log) = logged(|| found(dir.path(), "tenant-b").unwrap());
        assert!(none.is_none());
        assert!(log.contains("tenant-b"), "{log}");
    }

    #[test]
    fn a_directory_that_does_not_list_stops_a_founding() {
        let (dir, file) = backed_up("tenant-a", crate::RELEASE_VERSION);
        let at = file.parent().unwrap();
        let mode = |m| std::fs::set_permissions(at, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o000);
        let refused = found(dir.path(), "tenant-a");
        mode(0o700);
        let e = format!("{:#}", refused.expect_err("stops"));
        assert!(e.starts_with("BAD_BACKUP: tenant-a: "), "{e}");

        std::fs::write(dir.path().join("tenant-b"), b"no directory").unwrap();
        stops(dir.path(), "tenant-b", "BAD_BACKUP", "tenant-b");
        symlink(dir.path().join("gone"), dir.path().join("tenant-c")).unwrap();
        stops(dir.path(), "tenant-c", "BAD_BACKUP", "tenant-c");
    }

    #[test]
    fn a_backup_whose_file_is_a_dangling_link_stops_a_founding() {
        let (dir, file) = backed_up("tenant-a", crate::RELEASE_VERSION);
        std::fs::remove_file(&file).unwrap();
        symlink(dir.path().join("gone"), &file).unwrap();
        let name = file.strip_prefix(dir.path()).unwrap().to_str().unwrap();
        stops(dir.path(), "tenant-a", "BAD_BACKUP", name);
    }

    #[test]
    fn a_manifest_left_without_its_file_stops_a_founding() {
        let (dir, file) = backed_up("tenant-a", crate::RELEASE_VERSION);
        std::fs::remove_file(&file).unwrap();
        let name = file.strip_prefix(dir.path()).unwrap().to_str().unwrap();
        stops(dir.path(), "tenant-a", "BAD_BACKUP", name);
    }

    #[test]
    fn a_damaged_backup_stops_a_founding_and_is_named() {
        let (dir, file) = backed_up("tenant-a", crate::RELEASE_VERSION);
        std::fs::write(&file, b"damaged").unwrap();
        let name = file.strip_prefix(dir.path()).unwrap().to_str().unwrap();
        stops(dir.path(), "tenant-a", "BAD_BACKUP", name);
        std::fs::write(file.with_extension("snap.manifest"), b"damaged").unwrap();
        stops(dir.path(), "tenant-a", "BAD_BACKUP", name);
    }

    #[test]
    fn a_founding_takes_no_older_backup_in_place_of_a_newer_releases() {
        let (dir, older) = backed_up("tenant-a", crate::RELEASE_VERSION);
        let newest = back_up(dir.path(), "tenant-a", "99.0.0", 10);
        assert_ne!(older, newest);
        let name = newest.strip_prefix(dir.path()).unwrap().to_str().unwrap();
        let code = "BACKUP_FROM_NEWER_RELEASE";
        stops(dir.path(), "tenant-a", code, name);
        stops(dir.path(), "tenant-a", code, "99.0.0");
    }

    #[test]
    fn an_organization_backup_from_a_newer_release_stops_a_founding() {
        let (dir, file) = backed_up("tenant-acme", "99.0.0");
        let name = file.strip_prefix(dir.path()).unwrap().to_str().unwrap();
        stops(dir.path(), "tenant-acme", "BACKUP_FROM_NEWER_RELEASE", name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn why_a_cluster_is_not_founded_is_told_without_the_file() {
        let of_file = |e: BackupError| eyre::Report::from(e).wrap_err("system/f.snap");
        let file = || "system/f.snap".to_owned();
        let cases = [
            (BackupError::NotFound(file()), "BACKUP_NOT_FOUND: "),
            (BackupError::Bad(file()), "BAD_BACKUP: "),
            (
                BackupError::UnknownFormat {
                    file: file(),
                    format: 9,
                    merod: "9.0.0".into(),
                },
                "UNKNOWN_BACKUP_FORMAT: ",
            ),
            (
                BackupError::NewerRelease {
                    file: file(),
                    backup: "9.0.0".into(),
                    own: "1.0.0".into(),
                },
                "BACKUP_FROM_NEWER_RELEASE: ",
            ),
        ];
        for (e, code) in cases {
            let told = why_not_founded(&of_file(e));
            assert!(told.starts_with(code) && !told.contains("f.snap"), "{told}");
        }
        let other = why_not_founded(&eyre::eyre!("/data/x does not read"));
        assert_eq!(other, "NOT_FOUNDED: the node's log says why");
    }
}
