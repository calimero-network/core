//! Restore points: the app group's state just before an upgrade, kept for an undo
//! (`SystemCmd::UndoUpgrade`; docs: protocol upgrades "Restore points and undo").
//!
//! A restore point is the app group's sealed snapshot, brought up to what the replica
//! that takes it has applied, copied with its manifest into that replica's
//! `<data>/restore-points/<app>/` exactly as a backup is written (`crate::backup::write`),
//! so the restore machinery (`Node::seed_restore`) seeds a new group from it. Every
//! upgrade that runs on an app's group takes one first (`api::upgrades::run_upgrade`),
//! on this node when it hosts the app, else on the first replica that answers
//! `internal/restore-point`; `UpgradeApp { restore_point }` names it in the log and the
//! app keeps it as its one undo (`AppRecord::restore_point`). It holds all the app's group had
//! committed when it was asked for, or it is not taken. A node keeps, per app, the
//! file the app's record names, the one the group's last switch names while the record lags behind
//! it, and any taken in the last [`RESTORE_POINT_GRACE`]; everything else goes in the sweep, as does
//! a file past the undo window, so storage stays bounded at about one copy of each
//! app's state. That copy counts as the app's storage, billed with the rest of its unit.
//! A node that cannot confirm the app's record and its group's last switch (cut off from a leader, or
//! installing a snapshot) keeps each file for as long as one that switch names.
//!
//! An undo is seeded by the node that holds the file (`seed_undo`); if that node is
//! gone, so is the undo (`409 RESTORE_POINT_UNAVAILABLE`, asked before any passkey), and so
//! it is while a file of the restore point is on no node that serves it: the restored group
//! could not end its restore without it.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calimero_log::Group;
use futures_util::StreamExt as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;
use tracing::{info, warn};

use super::restore::{noted, Look};
use super::{off_workers, Node, SegmentPin};
use crate::app::AppMachine;
use crate::backup::{stamp, BackupError, FileStamp, Found};
use crate::error::ApiError;
use crate::system::cluster_version::Feature;
use crate::types::{AppRecord, LeftGroup, RestorePointFile, RestoreSource, UNDO_WINDOW_SECS};

/// Where restore points go, under the node's data directory.
pub const RESTORE_POINTS_DIR: &str = "restore-points";

/// Where the states undos took back are kept, under the node's data directory: each app's
/// newest state before its undo, for an operator to restore (`ops restore --backup`).
pub const KEPT_STATES_DIR: &str = "kept-states";

/// How long a kept state stays, at most [`MAX_RESTORE_POINTS_PER_APP`] of them per app.
pub const KEPT_STATE_FOR: Duration = Duration::from_secs(UNDO_WINDOW_SECS);

/// How long a restore point no record names yet is kept: the upgrade it was taken for
/// may not be logged yet.
pub const RESTORE_POINT_GRACE: Duration = Duration::from_secs(3600);

/// The most restore point files a node keeps of one app: the one its record names and
/// the newest taken since. Taking another drops the oldest beyond it, so a peer that asks
/// for one again and again fills no disk.
pub const MAX_RESTORE_POINTS_PER_APP: usize = 3;

/// How many groups' leaders a sweep asks at once.
const CONFIRMED_AT_ONCE: usize = 16;

/// How often a node sweeps its restore points.
pub const RESTORE_POINT_SWEEP_EVERY: Duration = Duration::from_secs(600);

/// The code of [`unavailable`].
const UNAVAILABLE: &str = "RESTORE_POINT_UNAVAILABLE";

/// How long the file an app's record names is kept from the upgrade's logged time, and one its
/// group alone names ([`Node::unrecorded_point`]), or may name, from when it was taken.
pub(crate) const NAMED_POINT_FOR: Duration = Duration::from_secs(UNDO_WINDOW_SECS + 86_400);

/// How often an undo looks whether the app it seeds is still held.
const HELD_PAUSE: Duration = Duration::from_millis(200);

/// How long a restore point may take on every replica together, so the upgrade it is for still
/// answers within [`super::SHARED_HTTP_TIMEOUT`].
pub const RESTORE_POINT_WAIT: Duration = Duration::from_secs(20);

/// How long the restore point of an update on its own may take, for which nobody waits: one long
/// wait is enough for a large app, even one written to all the time.
pub const AUTO_RESTORE_POINT_WAIT: Duration = Duration::from_secs(300);

/// The end of that time left to the other replicas once this node could not take it.
const PEERS_WAIT: Duration = Duration::from_secs(8);

/// The end of a replica's time left to copy the snapshot, so it must be there before that.
const COPY_WAIT: Duration = Duration::from_secs(2);

/// How long the group's leader is asked for again, as while it changes, and for each try.
const LEADER_WAIT: Duration = Duration::from_secs(4);
const LEADER_TRY: Duration = Duration::from_secs(2);
const LEADER_PAUSE: Duration = Duration::from_millis(200);

/// How long a replica asked for a restore point waits to apply what its group committed.
const CATCH_UP_WAIT: Duration = Duration::from_secs(5);

/// How long an undo waits for the check of its files, which goes on after that.
const FILES_WAIT: Duration = Duration::from_secs(20);

/// How long after its check's end, or the last undo that asked for it, a restore point's files are
/// held out of the segment sweep and what was read of them is known.
const CHECKED_HOLD: Duration = Duration::from_secs(600);

/// How many checks of restore points' files a node runs at once; the others wait their turn.
pub(super) const CHECKS_AT_ONCE: usize = 2;

/// Why a check did not find all files; `lost`: trying again at once does not help.
#[derive(Clone, Debug)]
struct NotWhole {
    lost: bool,
    why: String,
}

impl NotWhole {
    const fn lost(why: String) -> Self {
        Self { lost: true, why }
    }

    fn for_now(why: &str) -> Self {
        Self {
            lost: false,
            why: format!("{why}; try again"),
        }
    }
}

/// How a check ended; `None` while it runs.
type Ended = Option<Result<(), NotWhole>>;

/// A restore point's state as [`stamp`] saw it when it was read, and the segments of its files.
struct Listed {
    stamp: Option<FileStamp>,
    found: Found,
    files: Vec<Vec<String>>,
}

/// The check of a restore point's files: one task that reads them all, whoever still waits for it.
pub(super) struct FilesCheck {
    until: Instant,
    ended: watch::Receiver<Ended>,
    /// Its task waits for one of the [`CHECKS_AT_ONCE`].
    waits: bool,
    /// The state and its files, once read.
    listed: Option<Arc<Listed>>,
    /// How many segments the files have.
    of: Option<usize>,
    /// The segments whose bytes were read and matched, which a later check reads no more. A new
    /// one once they are forgotten ([`Node::forget_check`]).
    read: Arc<Mutex<HashSet<String>>>,
    _pin: Option<SegmentPin>,
}

impl FilesCheck {
    fn runs(&self) -> bool {
        self.ended.borrow().is_none() && self.ended.has_changed().is_ok()
    }
}

/// [`FilesCheck`] by their restore point's SHA-256.
pub(super) type FilesChecks = Mutex<HashMap<String, FilesCheck>>;

/// How far the check of a restore point's files is: `read` of its `of` segments.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FilesState {
    state: FilesRead,
    read: usize,
    of: Option<usize>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum FilesRead {
    NotChecked,
    Waiting,
    Reading,
    Checked,
    Missing,
}

/// The segments each restore point and kept state of this node lists, by its file.
pub(super) type StateSegments = Mutex<HashMap<PathBuf, Arc<Vec<String>>>>;

/// Asks `leader` again for up to [`LEADER_WAIT`] while no leader answers, never past `by`.
async fn leader_index<F: Future<Output = Option<u64>>>(
    by: tokio::time::Instant,
    leader: impl Fn() -> F,
) -> Result<u64, ApiError> {
    let ask = || async {
        let index = tokio::time::timeout(LEADER_TRY, leader()).await;
        index.ok().flatten().ok_or(())
    };
    let asked = super::retry_within(LEADER_WAIT, LEADER_PAUSE, ask);
    (tokio::time::timeout_at(by, asked).await.ok())
        .and_then(Result::ok)
        .ok_or_else(|| ApiError::unavailable("the app's group has no leader; try again"))
}

/// The field of `internal/restore-point`'s answer beside index 0: the app's `init` never applied, as
/// its group's leader confirmed.
pub(crate) const NEVER_STARTED: &str = "neverStarted";

/// `409 RESTORE_POINT_UNAVAILABLE`: the node that holds the restore point does not
/// answer, or no longer has it.
fn unavailable(why: &str) -> ApiError {
    ApiError::new(409, UNAVAILABLE, why)
}

impl Node {
    /// This node's restore point directory.
    pub(crate) fn restore_points_dir(&self) -> PathBuf {
        self.config.data_dir.join(RESTORE_POINTS_DIR)
    }

    /// Where the states undos took back are kept on this node.
    pub(crate) fn kept_states_dir(&self) -> PathBuf {
        self.config.data_dir.join(KEPT_STATES_DIR)
    }

    /// The kept state of `app_id` named `name`, when this node has it.
    pub(crate) fn kept_state(&self, app_id: &str, name: &str) -> Option<crate::backup::Found> {
        let dir = self.kept_states_dir();
        off_workers(|| crate::backup::find(&dir, self.cluster_key(), app_id, name)).ok()
    }

    /// Copy the snapshot of `app_id`'s group into `dir` beside its manifest, once it holds all
    /// the group had committed when this was asked, or `at_least`. `503` when that takes longer
    /// than `wait`, the copy included; the snapshot goes on being built, so the next try finds it further.
    pub(crate) async fn copy_state_here(
        &self,
        app_id: &str,
        wait: Duration,
        at_least: Option<u64>,
        dir: PathBuf,
    ) -> Result<RestorePointFile, ApiError> {
        #[cfg(feature = "testing")]
        if crate::testing::restore_points_fail() {
            return Err(ApiError::unavailable(
                "the restore point was not taken (testing::fail_restore_points)",
            ));
        }
        let g = self
            .hosted(app_id)
            .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
        let internal = |e: &dyn std::fmt::Display| {
            ApiError::internal(&format!("the restore point was not taken: {e}"))
        };
        let late = || {
            ApiError::unavailable(
                "this replica has no snapshot yet of all the app wrote; try again",
            )
        };
        let by = tokio::time::Instant::now() + wait.saturating_sub(COPY_WAIT);
        #[cfg(feature = "testing")]
        let by = (crate::testing::RESTORE_POINT_WAIT.get(&self.config.data_dir))
            .or_else(|| {
                let short = crate::testing::SHORT_RESTORE_POINT_WAIT.get(&self.config.data_dir);
                short.filter(|_| wait <= RESTORE_POINT_WAIT)
            })
            .map_or(by, |wait| tokio::time::Instant::now() + wait);
        let needed = match at_least {
            Some(index) => index,
            None => leader_index(by, || self.app_read_round(&g, app_id)).await?,
        };
        let left = by.saturating_duration_since(tokio::time::Instant::now());
        if !g.wait_applied(needed, CATCH_UP_WAIT.min(left)).await {
            return Err(ApiError::unavailable(
                "this replica is behind the app's group",
            ));
        }
        let ended = tokio::time::sleep_until(by);
        #[cfg(feature = "testing")]
        let ended = async {
            tokio::select! {
                () = ended => {}
                () = crate::testing::restore_point_given_up(&self.config.data_dir) => {}
            }
        };
        let snap = tokio::select! {
            biased;
            snap = self.fresh_snapshot(&g) => {
                snap.map(|(last, id, file)| Some((last.map_or(0, |l| l.index), id, file)))
            }
            // The one there now may still hold all that is needed.
            () = ended => self.engine.snapshot_file(g.id()),
        };
        let (mut index, snapshot_id, file) = snap
            .map_err(|e| internal(&e))?
            .filter(|(index, ..)| *index >= needed)
            .ok_or_else(late)?;
        let holds = off_workers(|| {
            super::restore::holds_app(self.cluster_key(), g.id(), &snapshot_id, &file)
        })
        .map_err(|e| internal(&e))?;
        if !holds {
            // Only the group's confirmed leader can tell an app that never started from one whose
            // state is elsewhere. Index 0 marks its point, which no undo goes back to.
            let never_started = g.read_strong(|m, _| m.state.bundle.is_none()).await;
            if !matches!(never_started, Ok(true)) {
                return Err(ApiError::unavailable("the app's group has no snapshot yet"));
            }
            index = 0;
        }
        let manifest = crate::backup::Manifest {
            format: crate::backup::FORMAT,
            merod: crate::RELEASE_VERSION.to_owned(),
            release: self.own_release(),
            app: app_id.to_owned(),
            group: g.id(),
            index,
            snapshot_id: snapshot_id.clone(),
            sha256: String::new(),
            written_at: crate::types::now_secs(),
            node: self.config.node_id,
        };
        let key = *self.cluster_key();
        let name = crate::backup::file_name(
            index,
            g.id(),
            &crate::backup::stored_id(app_id, &snapshot_id),
        );
        let found = off_workers(|| {
            std::fs::create_dir_all(&dir)?;
            if !crate::backup::write(&dir, &key, &file, &manifest)? {
                // Taken again: kept from now on, as no record names it yet.
                for name in [&name, &format!("{name}{}", crate::backup::MANIFEST_SUFFIX)] {
                    let path = dir.join(app_id).join(name);
                    #[expect(clippy::disallowed_methods, reason = "only its time is set")]
                    let file = std::fs::File::options().write(true).open(path)?;
                    file.set_modified(std::time::SystemTime::now())?;
                }
            }
            let found =
                crate::backup::find(&dir, &key, app_id, &name).map_err(|e| eyre::eyre!("{e}"))?;
            self.keep_newest_restore_points(&dir.join(app_id), app_id, &name);
            Ok::<_, eyre::Report>(found)
        })
        .map_err(|e| internal(&format!("{e:#}")))?;
        info!(app = %app_id, index, "copied an app's state");
        let file = RestorePointFile {
            node: self.config.node_id,
            group: g.id(),
            source: RestoreSource {
                name: found.name.clone(),
                sha256: found.sha256.clone(),
                index: found.index,
            },
        };
        if let Some(me) = self.shared() {
            let app_id = app_id.to_owned();
            self.spawn_until_stopped(async move { me.fetch_state_files(&app_id, &found).await });
        }
        Ok(file)
    }

    /// Fetch the segments `found`'s files list and this node lacks while the app's other replicas
    /// still serve them: a file's bytes are on a majority only at first, and a deleted file's
    /// are served by nobody.
    async fn fetch_state_files(&self, app_id: &str, found: &crate::backup::Found) {
        let files = match self.files_of_backup(found) {
            Ok(files) => files,
            Err(e) => {
                warn!(app = %app_id, code = %e.code, "the files of a copied state do not read");
                return;
            }
        };
        let missing = self
            .files_missing(app_id, found, &files, Look::Listed)
            .await;
        let missing = missing.files;
        if missing > 0 {
            warn!(app = %app_id, missing, "a copied state lists files whose bytes no node serves");
        }
        let segments = Arc::new(files.into_iter().flatten().collect());
        let _prev = (self.state_segments.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .insert(found.path.clone(), segments);
    }

    /// Drop `app_id`'s files in `app_dir` beyond [`MAX_RESTORE_POINTS_PER_APP`],
    /// oldest first, never `taken`, the one its record names nor [`Self::unrecorded_point`].
    fn keep_newest_restore_points(&self, app_dir: &std::path::Path, app_id: &str, taken: &str) {
        let app = self.app_here(app_id);
        let recorded =
            |a: &AppRecord| Some(a.restore_point.as_ref()?.file.as_ref()?.source.name.clone());
        let named = [
            app.as_ref().and_then(recorded),
            self.hosted(app_id)
                .and_then(|g| self.unrecorded_point(app.as_ref()?, &g)),
        ];
        let Ok(files) = std::fs::read_dir(app_dir) else {
            return;
        };
        let mut snaps: Vec<(std::time::SystemTime, String)> = files
            .flatten()
            .filter_map(|f| {
                let name = f.file_name().to_string_lossy().into_owned();
                let snap =
                    !name.starts_with('.') && !name.ends_with(crate::backup::MANIFEST_SUFFIX);
                let at = f.metadata().and_then(|m| m.modified()).ok()?;
                snap.then_some((at, name))
            })
            .collect();
        snaps.sort();
        let excess = snaps.len().saturating_sub(MAX_RESTORE_POINTS_PER_APP);
        for (_, name) in snaps.into_iter().take(excess) {
            if name == taken || named.iter().flatten().any(|n| *n == name) {
                continue;
            }
            let _gone = std::fs::remove_file(app_dir.join(&name));
            let _gone = std::fs::remove_file(
                app_dir.join(format!("{name}{}", crate::backup::MANIFEST_SUFFIX)),
            );
        }
    }

    /// The file here that the last switch of `app`'s `group` names, while the app's record does not
    /// name the code the group runs: a later try of that upgrade records it.
    fn unrecorded_point(&self, app: &AppRecord, group: &Group<AppMachine>) -> Option<String> {
        group.read_local(|m, _| {
            let head = &m.state.component.head;
            let point = &head.switched.as_ref()?.restore_point;
            let recorded = m.state.bundle.as_ref() == Some(&app.bundle)
                && head.compute_bundle == app.compute_bundle;
            (!recorded && point.node == self.config.node_id).then(|| point.source.name.clone())
        })
    }

    /// Whether the node that took the restore point `file` of `app_id` still has it.
    ///
    /// # Errors
    /// `503` when that node does not answer, or could not read it.
    pub(crate) async fn has_restore_point(
        &self,
        app_id: &str,
        file: &RestorePointFile,
    ) -> Result<bool, ApiError> {
        if file.node == self.config.node_id {
            return match off_workers(|| self.point_here(app_id, file, false)) {
                Err(e) if e.code != UNAVAILABLE => Err(e),
                found => Ok(found.is_ok()),
            };
        }
        let Some(addr) = self.sys(|s| s.replica_node(&file.node).map(|n| n.addr.clone())) else {
            return Ok(false);
        };
        let body = json!({ "app": app_id, "op": "look", "file": file });
        let silent = "the node that holds the restore point does not answer; try again";
        let asked = self.peer_post_answer(&addr, "internal/restore-point", &body);
        let (status, answer) = asked.await.map_err(|_| ApiError::unavailable(silent))?;
        if status.is_success() {
            return Ok(true);
        }
        match serde_json::from_value::<ApiError>(answer) {
            Ok(e) if e.code == UNAVAILABLE => Ok(false),
            _ => Err(ApiError::unavailable(silent)),
        }
    }

    /// What the group of `app` has committed, as its leader confirms it: `None` when no leader
    /// answers.
    async fn committed_index(&self, app: &AppRecord) -> Option<u64> {
        let hosted = self.hosted(&app.app_id);
        match hosted.filter(|g| g.id() == app.group) {
            Some(g) => self.newest_entry(&g, &app.app_id).await,
            None => self.ask_leader_index(&app.app_id, app.group).await,
        }
    }

    /// Take a restore point of `app` before an upgrade, holding all its group has committed:
    /// here when this node hosts it, else, or when it cannot, on the first of its other
    /// replicas that does. All of it takes at most `wait`.
    pub(crate) async fn take_restore_point(
        &self,
        app: &AppRecord,
        wait: Duration,
    ) -> Result<RestorePointFile, ApiError> {
        self.copy_state(app, "take", wait).await
    }

    /// Keep the newest state of `app` before an undo takes it back, on the replicas
    /// [`Self::take_restore_point`] asks.
    pub(crate) async fn keep_state(&self, app: &AppRecord) -> Result<RestorePointFile, ApiError> {
        self.copy_state(app, "keep", RESTORE_POINT_WAIT).await
    }

    /// Have `op` of `internal/restore-point` done for `app` within `wait`: on this
    /// node when it hosts it, else, or when it cannot, on the first of the others to do it.
    async fn copy_state(
        &self,
        app: &AppRecord,
        op: &str,
        wait: Duration,
    ) -> Result<RestorePointFile, ApiError> {
        let peers = self.other_replicas(app);
        let by = tokio::time::Instant::now() + wait;
        if peers.is_empty() && self.hosted(&app.app_id).is_none() {
            return Err(ApiError::unavailable("no replica of the app is registered"));
        }
        let needed = leader_index(by, || self.committed_index(app)).await?;
        // A replica behind on the directory may still hold the group of before a restore.
        let of_app = |file: &RestorePointFile| file.group == app.group;
        let mut last = None;
        if self.hosted(&app.app_id).is_some() {
            let left = by.saturating_duration_since(tokio::time::Instant::now());
            let wait = if peers.is_empty() {
                left
            } else {
                left.saturating_sub(PEERS_WAIT)
            };
            let (at_least, dir) = if op == "keep" {
                (None, self.kept_states_dir())
            } else {
                (Some(needed), self.restore_points_dir())
            };
            let copied = self.copy_state_here(&app.app_id, wait, at_least, dir).await;
            match copied {
                Ok(file) if of_app(&file) => return Ok(file),
                Ok(_) => last = Some(ApiError::unavailable("this replica holds another group")),
                Err(e) => last = Some(e),
            }
        }
        if let Some(e) = last.filter(|_| peers.is_empty()) {
            return Err(e);
        }
        let mut body = json!({ "app": app.app_id, "op": op });
        let waited = PEERS_WAIT;
        #[cfg(feature = "testing")]
        let waited =
            (crate::testing::SHORT_RESTORE_POINT_WAIT.get(&self.config.data_dir)).unwrap_or(waited);
        loop {
            let asked_at = tokio::time::Instant::now();
            let asked = peers.iter().map(|addr| {
                Box::pin(async {
                    let mut answer = self
                        .peer_post(addr, "internal/restore-point", &body)
                        .await?;
                    let never_started = (answer.as_object_mut())
                        .and_then(|a| a.remove(NEVER_STARTED))
                        .is_some_and(|v| v == true);
                    let file: RestorePointFile = serde_json::from_value(answer)?;
                    eyre::ensure!(of_app(&file), "it holds another group of the app");
                    // A replica may answer an older snapshot.
                    let index = file.source.index;
                    let whole = index >= needed || (never_started && index == 0);
                    eyre::ensure!(whole, "its snapshot is older");
                    Ok::<_, eyre::Report>(file)
                })
            });
            let asked = asked.collect::<Vec<_>>();
            let asked = futures_util::future::select_ok(asked);
            let answer = tokio::time::timeout_at(by, asked).await;
            match answer.map(|a| a.map(|(file, _rest)| file)) {
                Ok(Ok(file)) => return Ok(file),
                // Each waits at most [`RESTORE_POINT_WAIT`]; one that waited builds its snapshot on,
                // which holds all of `needed` once it is there.
                Ok(Err(_)) if wait > RESTORE_POINT_WAIT && asked_at.elapsed() >= waited => {
                    body["atLeast"] = json!(needed);
                }
                Ok(Err(e)) => return Err(ApiError::unavailable(&format!("{e:#}"))),
                Err(_) => {
                    return Err(ApiError::unavailable(
                        "no replica has a snapshot yet of all the app wrote; try again",
                    ))
                }
            }
        }
    }

    fn files_checks(&self) -> MutexGuard<'_, HashMap<String, FilesCheck>> {
        (self.files_checks.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// Refused until a check read every file of the restore point `file` whole on this node, which
    /// would seed the undo: once the undo is logged the other nodes serve those of the group it
    /// leaves no more. Starts the check, or joins the one that runs, and waits [`FILES_WAIT`].
    async fn require_files(&self, app_id: &str, file: &RestorePointFile) -> Result<(), ApiError> {
        let mut ended = self.check_files(app_id, file)?;
        let wait = FILES_WAIT;
        #[cfg(feature = "testing")]
        let wait = (crate::testing::FILES_WAIT.get(&self.config.data_dir)).unwrap_or(wait);
        let ended = async { (ended.wait_for(Option::is_some).await).map_or(None, |e| e.clone()) };
        match tokio::time::timeout(wait, ended).await {
            Ok(Some(Ok(()))) => Ok(()),
            Ok(Some(Err(e))) => Err(unavailable(&e.why)),
            Ok(None) => Err(unavailable(
                "the check of the restore point's files stopped; try again",
            )),
            Err(_) => {
                let (files, _) = self.files_state(&file.source.sha256);
                if matches!(files.state, FilesRead::Waiting) {
                    return Err(unavailable(
                        "the restore point's node checks the files of other apps, and this one \
                         waits for its turn; try again",
                    ));
                }
                let far = (files.of).map_or_else(String::new, |of| {
                    format!(", {} of {of} segments so far", files.read)
                });
                Err(unavailable(&format!(
                    "the restore point's node is still reading its files{far}; try again"
                )))
            }
        }
    }

    /// Forget what the check of the restore point `sha256` found, as a fill from it failed.
    pub(super) fn forget_check(&self, sha256: &str) {
        if let Some(check) = self.files_checks().get_mut(sha256) {
            check.listed = None;
            check.of = None;
            check.read = Arc::default();
        }
    }

    fn checked_hold(&self) -> Duration {
        #[cfg(feature = "testing")]
        if let Some(hold) = crate::testing::CHECKED_HOLD.get(&self.config.data_dir) {
            return hold;
        }
        CHECKED_HOLD
    }

    /// The end of the check of `file`'s files, which this starts unless it runs.
    fn check_files(
        &self,
        app_id: &str,
        file: &RestorePointFile,
    ) -> Result<watch::Receiver<Ended>, ApiError> {
        let me =
            (self.shared()).ok_or_else(|| ApiError::unavailable("the node is shutting down"))?;
        let until = Instant::now() + self.checked_hold();
        let (end, ended) = watch::channel(None);
        let mut checks = self.files_checks();
        let check = (checks.entry(file.source.sha256.clone())).or_insert_with(|| FilesCheck {
            until,
            ended: watch::channel(Some(Ok(()))).1,
            waits: false,
            listed: None,
            of: None,
            read: Arc::default(),
            _pin: None,
        });
        check.until = until;
        if check.runs() {
            return Ok(check.ended.clone());
        }
        check.ended = ended.clone();
        check.waits = true;
        let read = Arc::clone(&check.read);
        drop(checks);
        let (app_id, file) = (app_id.to_owned(), file.clone());
        self.spawn_until_stopped(async move {
            let mut outcome = me.read_files(&app_id, &file, &read).await;
            if let Some(check) = me.files_checks().get_mut(&file.source.sha256) {
                check.until = Instant::now() + me.checked_hold();
                if !Arc::ptr_eq(&check.read, &read) {
                    outcome = Err(NotWhole::for_now(
                        "the restore point's files were lost while they were checked",
                    ));
                }
            }
            let _before = end.send_replace(Some(outcome));
        });
        Ok(ended)
    }

    /// Reads and checks each segment of `file`'s files that `read` does not note, after each one
    /// missing here was asked of the other nodes. Needs one of the [`CHECKS_AT_ONCE`] only where it
    /// has something to read.
    async fn read_files(
        &self,
        app_id: &str,
        file: &RestorePointFile,
        read: &Arc<Mutex<HashSet<String>>>,
    ) -> Result<(), NotWhole> {
        let sha256 = &file.source.sha256;
        if (self.listed(sha256)).is_some_and(|listed| self.noted_and_here(&listed.files, read)) {
            return Ok(());
        }
        let _turn = self.check_turns.acquire().await;
        if let Some(check) = self.files_checks().get_mut(sha256) {
            check.waits = false;
        }
        let listed = if let Some(listed) = self.listed(sha256) {
            listed
        } else {
            let stamp = off_workers(|| {
                stamp((self.restore_points_dir().join(app_id)).join(&file.source.name))
            });
            let found =
                off_workers(|| self.point_here(app_id, file, true)).map_err(|e| NotWhole {
                    lost: e.code == UNAVAILABLE,
                    why: e.message,
                })?;
            let files = (self.files_of_backup(&found)).map_err(|e| NotWhole::lost(e.message))?;
            let all: HashSet<String> = files.iter().flatten().cloned().collect();
            let listed = Arc::new(Listed {
                stamp,
                found,
                files,
            });
            let mut checks = self.files_checks();
            // Not where it was forgotten meanwhile.
            if let Some(check) = (checks.get_mut(sha256)).filter(|c| Arc::ptr_eq(&c.read, read)) {
                check.listed = Some(Arc::clone(&listed));
                check.of = Some(all.len());
                check._pin = Some(self.pin_segments(&all.into_iter().collect::<Vec<_>>()));
            }
            listed
        };
        let Listed { found, files, .. } = &*listed;
        let missing = self.files_missing(app_id, found, files, Look::Checked(read));
        let missing = missing.await;
        if missing.files == 0 {
            return Ok(());
        }
        if missing.unkept {
            return Err(NotWhole::for_now(
                "a file of the restore point could not be stored on its node",
            ));
        }
        if missing.silent > 0 {
            return Err(NotWhole::for_now(&format!(
                "{} of the {} file(s) of the restore point are on no node that answered, and {} \
                 node(s) gave no usable answer",
                missing.files,
                files.len(),
                missing.silent
            )));
        }
        Err(NotWhole::lost(
            "a file of the restore point is no longer on any node that serves it, so the undo \
             could not bring the app back"
                .to_owned(),
        ))
    }

    /// The state of the restore point `sha256` and its files as a check listed them, while its file
    /// is the one that was read.
    fn listed(&self, sha256: &str) -> Option<Arc<Listed>> {
        let listed = (self.files_checks().get(sha256)).and_then(|c| c.listed.clone())?;
        let now = off_workers(|| stamp(listed.found.path.clone()));
        (now.is_some() && now == listed.stamp).then_some(listed)
    }

    /// Whether `read` notes every segment of `files` and each is still listed here.
    fn noted_and_here(&self, files: &[Vec<String>], read: &Mutex<HashSet<String>>) -> bool {
        let mut all = files.iter().flatten();
        let notes = noted(read).clone();
        all.clone().all(|hash| notes.contains(hash))
            && off_workers(|| all.all(|hash| self.engine.has_segment(hash).unwrap_or(false)))
    }

    /// How far the check of the restore point `sha256` is, and why it cannot be undone to where a
    /// check found so. Reads no file.
    fn files_state(&self, sha256: &str) -> (FilesState, Option<String>) {
        let checks = self.files_checks();
        let Some(check) = checks.get(sha256) else {
            let state = FilesRead::NotChecked;
            return (
                FilesState {
                    state,
                    read: 0,
                    of: None,
                },
                None,
            );
        };
        let (read, of) = (noted(&check.read).len(), check.of);
        let runs = check.runs();
        let (state, why) = match &*check.ended.borrow() {
            None if runs && check.waits => (FilesRead::Waiting, None),
            None if runs => (FilesRead::Reading, None),
            Some(Ok(())) if of == Some(read) => (FilesRead::Checked, None),
            Some(Err(e)) if e.lost => (FilesRead::Missing, Some(e.why.clone())),
            _ => (FilesRead::NotChecked, None),
        };
        (FilesState { state, read, of }, why)
    }

    /// The restore point `file` of `app_id` on this node by its manifest, with `read` by its own
    /// bytes too.
    ///
    /// # Errors
    /// [`unavailable`] where it is gone or another one, else `503`: a failed read may pass.
    fn point_here(
        &self,
        app_id: &str,
        file: &RestorePointFile,
        read: bool,
    ) -> Result<Found, ApiError> {
        let unread = |e: String| {
            ApiError::unavailable(&format!("the restore point did not read: {e}; try again"))
        };
        let dir = self.restore_points_dir();
        let name = &file.source.name;
        let found = crate::backup::find_unread(&dir, self.cluster_key(), app_id, name).map_err(
            |e| match e {
                BackupError::NotFound(_) => unavailable(&format!("the restore point is gone: {e}")),
                e => unread(e.to_string()),
            },
        )?;
        let mut logged = found.sha256 == file.source.sha256;
        if logged && read {
            let sha256 = crate::backup::file_sha256(&found.path);
            logged = sha256.map_err(|e| unread(e.to_string()))? == file.source.sha256;
        }
        if !logged {
            return Err(unavailable(
                "the restore point is gone: the file on its node is not the one logged",
            ));
        }
        Ok(found)
    }

    /// On the node that holds `file`: whether it is there, its files too where `check`
    /// ([`Self::require_files`]), else how far their check is (`files`, and `missing`: why it found
    /// one lost), and when the restore point was taken (`takenAt`, Unix seconds, this node's clock
    /// as a write's is its leader's), for the undo's answer. What the app wrote since the undo reads
    /// from a majority of its replicas, as this node may be behind its group
    /// (`api::undo::lost_writes`).
    pub(crate) async fn restore_point_here(
        &self,
        app_id: &str,
        file: &RestorePointFile,
        check: bool,
    ) -> Result<Value, ApiError> {
        let found = self.point_here(app_id, file, false)?;
        // The group's seed reads the rows (`seed_restore`): too slow for the time a check has.
        if found.index == 0 {
            return Err(unavailable("the restore point holds no app state"));
        }
        if check {
            self.require_files(app_id, file).await?;
        }
        let (files, missing) = self.files_state(&file.source.sha256);
        Ok(json!({
            "takenAt": found.manifest.as_ref().map(|m| m.written_at),
            "files": files,
            "missing": missing,
        }))
    }

    /// [`Self::restore_point_here`] asked of the node that holds `file`.
    pub(crate) async fn restore_point_status(
        &self,
        app_id: &str,
        file: &RestorePointFile,
        check: bool,
    ) -> Result<Value, ApiError> {
        if file.node == self.config.node_id {
            let here = self.restore_point_here(app_id, file, check).await;
            return here.map_err(|e| unavailable(&e.message));
        }
        let addr = self
            .sys(|s| s.replica_node(&file.node).map(|n| n.addr.clone()))
            .ok_or_else(|| unavailable("the node that holds the restore point is gone"))?;
        // A node of the release before knows `check` alone.
        let look = !check && self.feature_logged(Feature::WholeUndos);
        let op = if look { "look" } else { "check" };
        let body = json!({ "app": app_id, "op": op, "file": file });
        let (status, v) = self
            .peer_post_answer(&addr, "internal/restore-point", &body)
            .await
            .map_err(|e| unavailable(&format!("{e:#}")))?;
        if status.is_success() {
            return Ok(v);
        }
        Err(unavailable(
            &serde_json::from_value::<ApiError>(v).map_or_else(
                |_| format!("the node that holds the restore point answered {status}"),
                |e| e.message,
            ),
        ))
    }

    /// On the node that holds `app_id`'s restore point, once `UndoUpgrade` put the app
    /// in `group` with this node as its seed: seed the group from it (in a task of its
    /// own, so a caller that goes away leaves nothing half done).
    pub(crate) fn seed_undo_here(&self, app_id: &str, group: u64) -> Result<(), ApiError> {
        let file = self
            .sys(|s| {
                s.apps
                    .records
                    .get(app_id)
                    .filter(|a| a.group == group)
                    .filter(|a| {
                        a.restore.as_ref().and_then(|r| r.seed) == Some(self.config.node_id)
                    })
                    .and_then(|a| a.restore_point.clone())
                    .and_then(|p| p.file.filter(|_| p.undone_at.is_some()))
            })
            .ok_or_else(|| {
                ApiError::conflict("no undo of that app into that group is under way here")
            })?;
        let found = off_workers(|| self.point_here(app_id, &file, true))
            .inspect_err(|_| self.forget_check(&file.source.sha256))?;
        let me = self
            .shared()
            .ok_or_else(|| ApiError::unavailable("the node is shutting down"))?;
        let app_id = app_id.to_owned();
        self.spawn_until_stopped(async move {
            // Another try may hold the app, or a move, which ends once this node dropped the group it
            // left: that waits for the seed, so the seed reads it before the move ends.
            let mut read = false;
            let moving = loop {
                let moving = me.begin_move(&app_id);
                let under_way = me.sys(|s| {
                    let app = s.apps.records.get(&app_id);
                    app.filter(|a| a.group == group && a.restore.is_some())
                        .cloned()
                });
                let Some(app) = under_way else {
                    return;
                };
                if let Some(moving) = moving {
                    break moving;
                }
                if !std::mem::replace(&mut read, true) {
                    // What fails here is tried again once the app is held no more.
                    let _read = me.read_secrets_again(&app).await;
                }
                if me.seed_has_read(&app_id) {
                    me.stop_read_group(&app_id).await;
                }
                tokio::time::sleep(HELD_PAUSE).await;
            };
            // `Node::resume_restore` ends a try that filled the group, which may take writes by now.
            if (me.hosted_even_empty(&app_id)).is_some_and(|g| {
                g.id() == group && g.read_local(|m, _| m.state.bundle.is_some())
            }) {
                return;
            }
            // The check before the undo read them: one lost since leaves the group empty.
            let _seeding = me.seeding.begin(&app_id);
            let done = match me.fetch_backup_segments(&app_id, &found).await {
                Ok(()) => (me.seed_restore(&app_id, group, &found, &moving, None)).await,
                Err(e) => Err(e),
            };
            if done.is_err() {
                me.forget_check(&found.sha256);
            }
            match done {
                Ok(_) => info!(app = %app_id, group, "undid an upgrade from its restore point"),
                Err(e) => {
                    warn!(app = %app_id, group, status = e.status, code = %e.code, "the undo's restore did not finish; it is taken up again later. Where this node does not hold the app's present secret values, send the undo again or restore the app with useBackupSecrets")
                }
            }
        });
        Ok(())
    }

    /// On `seed`, the node that holds `app_id`'s restore point, before the undo `request` is
    /// logged: [`Self::hold_secrets`] with that point's SHA-256 and the caller's choice, or with
    /// no `hold` drop what it kept. Answers what the undo's entry says of the group the app leaves.
    pub(crate) async fn undo_secrets_on(
        &self,
        seed: u64,
        (app_id, request): (&str, &str),
        hold: Option<(&str, bool)>,
    ) -> Result<Option<LeftGroup>, ApiError> {
        if seed == self.config.node_id {
            let Some((source, use_backup)) = hold else {
                self.forget_secrets_of(app_id, request).await;
                return Ok(None);
            };
            let held = self.hold_secrets(app_id, (source, request), use_backup);
            return held.await.map(Some);
        }
        let body = match hold {
            Some((source, use_backup)) => json!({ "app": app_id, "op": "holdSecrets",
                "request": request, "source": source, "useBackupSecrets": use_backup }),
            None => json!({ "app": app_id, "op": "forgetSecrets", "request": request }),
        };
        let gone = || unavailable("the node that holds the restore point does not answer");
        let addr = self.sys(|s| s.replica_node(&seed).map(|n| n.addr.clone()));
        let addr = addr.ok_or_else(gone)?;
        let asked = self.peer_post(&addr, "internal/restore-point", &body);
        let refused = |e: eyre::Report| e.downcast::<ApiError>().unwrap_or_else(|_| gone());
        let answer = asked.await.map_err(refused)?;
        // Nothing where it only dropped them.
        serde_json::from_value(answer).map_err(|_| gone())
    }

    /// Start seeding `app_id`'s undo into `group` on `seed`, the node that holds its
    /// restore point.
    pub(crate) async fn seed_undo(
        &self,
        app_id: &str,
        group: u64,
        seed: u64,
    ) -> Result<(), ApiError> {
        if seed == self.config.node_id {
            // The undo was committed through the system leader: this node may not have
            // applied it yet, and seeds only an undo its own state holds.
            let _caught_up = self.sys_fresh().await;
            return self.seed_undo_here(app_id, group);
        }
        let addr = self
            .sys(|s| s.replica_node(&seed).map(|n| n.addr.clone()))
            .ok_or_else(|| unavailable("the node that holds the restore point is gone"))?;
        let body = json!({ "app": app_id, "op": "seed", "group": group });
        self.peer_post(&addr, "internal/restore-point", &body)
            .await
            .map(|_| ())
            .map_err(|e| unavailable(&format!("{e:#}")))
    }

    /// The segments the restore points and kept states here list, which the sweep leaves while
    /// those files are there; none while the disk is low. Blocking file work.
    pub(super) fn held_for_undo(&self) -> HashSet<String> {
        let mut known = (self.state_segments.lock()).unwrap_or_else(PoisonError::into_inner);
        let before = std::mem::take(&mut *known);
        for dir in [self.restore_points_dir(), self.kept_states_dir()] {
            for app in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let app_id = app.file_name().to_string_lossy().into_owned();
                for file in std::fs::read_dir(app.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let name = file.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') || name.ends_with(crate::backup::MANIFEST_SUFFIX) {
                        continue;
                    }
                    let listed = before.get(&file.path()).cloned().map_or_else(
                        || self.segments_of_state(&dir, &app_id, &name).map(Arc::new),
                        Ok,
                    );
                    match listed {
                        Ok(segments) => {
                            let _new = known.insert(file.path(), segments);
                        }
                        Err(kind) => {
                            warn!(app = %app_id, file = %name, kind, "the files of a restore point do not read: their bytes are not held")
                        }
                    }
                }
            }
        }
        let held: HashSet<String> = known.values().flat_map(|s| s.iter().cloned()).collect();
        if !held.is_empty() && super::backup_files::disk_is_low(&self.config.data_dir) {
            warn!(
                segments = held.len(),
                "the disk is low: file bytes an undo needs are not held back from deletion"
            );
            return HashSet::new();
        }
        held
    }

    fn segments_of_state(
        &self,
        dir: &std::path::Path,
        app_id: &str,
        name: &str,
    ) -> Result<Vec<String>, String> {
        let found = crate::backup::find(dir, self.cluster_key(), app_id, name)
            .map_err(|e| e.code().to_owned())?;
        let files = self.files_of_backup(&found).map_err(|e| e.code)?;
        Ok(files.into_iter().flatten().collect())
    }

    /// Delete the restore points of this node no app's record names, once
    /// `RESTORE_POINT_GRACE` old, those past the undo window, and the kept states past
    /// [`KEPT_STATE_FOR`] or of an app that is gone; never the file an unfinished restore fills
    /// its app from.
    pub async fn sweep_restore_points(&self) {
        self.files_checks()
            .retain(|_, c| c.runs() || c.until > Instant::now());
        let unsure = off_workers(|| self.sweep_points(&HashMap::new()));
        let confirmed: HashMap<_, _> = futures_util::stream::iter(unsure)
            .map(|app_id| async move {
                let confirmed = self.confirmed_point(&app_id).await?;
                Some((app_id, confirmed))
            })
            .buffer_unordered(CONFIRMED_AT_ONCE)
            .filter_map(std::future::ready)
            .collect()
            .await;
        off_workers(|| {
            let _unsure = self.sweep_points(&confirmed);
            self.sweep_states(&self.kept_states_dir(), |app, _| {
                app.map_or(Duration::ZERO, |_| KEPT_STATE_FOR)
            });
        });
    }

    /// The record of `app_id` as its organization's group confirms it, and [`Self::unrecorded_point`]
    /// once this node applied all that the app's group committed; `None` where either is not to be
    /// had.
    async fn confirmed_point(&self, app_id: &str) -> Option<(AppRecord, Option<String>)> {
        let app = self.app_now(app_id, &[]).await.ok()?.0;
        let group = self.hosted(app_id).filter(|g| g.id() == app.group)?;
        if !self.applied_confirmed(&group, app_id).await {
            return None;
        }
        let unrecorded = self.unrecorded_point(&app, &group);
        Some((app, unrecorded))
    }

    /// Sweeps the restore points by `confirmed`, the [`Self::confirmed_point`] of each app. Answers
    /// the apps missing there, whose files it kept as if their groups' last switches named them.
    fn sweep_points(
        &self,
        confirmed: &HashMap<String, (AppRecord, Option<String>)>,
    ) -> HashSet<String> {
        let mut unsure = HashSet::new();
        let now = crate::types::now_secs();
        self.sweep_states(&self.restore_points_dir(), |here, name| {
            let known = here.and_then(|a| confirmed.get(&a.app_id));
            let app = known.map(|(now, _)| now).or(here);
            let recorded = app.and_then(|a| a.restore_point.as_ref()).filter(|p| {
                let named =
                    |f: &RestorePointFile| f.node == self.config.node_id && f.source.name == name;
                p.file.as_ref().is_some_and(named)
            });
            // An upgrade recorded late names a file older than itself.
            if recorded.is_some_and(|p| now.saturating_sub(p.at) < NAMED_POINT_FOR.as_secs()) {
                return Duration::MAX;
            }
            let Some(app) = app else {
                return RESTORE_POINT_GRACE;
            };
            match known {
                Some((_, named)) if named.as_deref() != Some(name) => RESTORE_POINT_GRACE,
                Some(_) => NAMED_POINT_FOR,
                None => {
                    let _new = unsure.insert(app.app_id.clone());
                    NAMED_POINT_FOR
                }
            }
        });
        unsure
    }

    /// Delete each file under `dir` older than `keep` says for its app's record and its name.
    fn sweep_states(
        &self,
        dir: &std::path::Path,
        mut keep: impl FnMut(Option<&AppRecord>, &str) -> Duration,
    ) {
        let Ok(apps) = std::fs::read_dir(dir) else {
            return;
        };
        let now = std::time::SystemTime::now();
        for app_dir in apps.flatten() {
            let app_id = app_dir.file_name().to_string_lossy().into_owned();
            let app = self.app_here(&app_id);
            let Ok(files) = std::fs::read_dir(app_dir.path()) else {
                continue;
            };
            let mut left = 0_usize;
            for f in files.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                let snapshot = name.trim_end_matches(crate::backup::MANIFEST_SUFFIX);
                let age = f
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| now.duration_since(t).ok())
                    .unwrap_or_default();
                let restore = app
                    .as_ref()
                    .and_then(|a| a.restore.as_ref()?.source.as_ref());
                if age < keep(app.as_ref(), snapshot) || restore.is_some_and(|s| s.name == snapshot)
                {
                    left += 1;
                } else if let Err(e) = std::fs::remove_file(f.path()) {
                    warn!(app = %app_id, file = %name, error = %e, "could not drop a restore point");
                }
            }
            if left == 0 {
                let _gone = std::fs::remove_dir(app_dir.path());
            }
        }
    }
}
