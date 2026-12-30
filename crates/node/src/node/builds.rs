//! States an app had at a minute, built for the operator to restore:
//! [The state of a minute](https://calimero-network.github.io/core/protocol/operator/#the-state-of-a-minute).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use super::restore::MISSING_NAMED;
use super::{backup_files, off_workers, Node};
use crate::backup::build::{self, Asked, Build, BuildError, Built, Room};
use crate::backup::chain::{Near, Refusal, Unproven, Want};
use crate::backup::{brought_back, BackupError, Found};
use crate::error::ApiError;
use crate::types::now_secs;

/// Where built states go, under the node's data directory.
pub const BUILT_DIR: &str = "built";

/// A state that was built: what to name in the restore, and what is known of it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StateBuilt {
    name: String,
    sha256: String,
    /// In Unix minutes, as `newest_minute` is.
    minute: u64,
    founding: String,
    group: u64,
    term: u64,
    index: u64,
    /// When the last entry it holds was applied, Unix seconds.
    at: u64,
    /// Up to when it holds every entry, Unix seconds: at most the end of the minute.
    as_of: u64,
    /// The last entry known to have come before the end of the minute, where the state lacks it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    later_index: Option<u64>,
    proven: bool,
    /// Why it is not proven, if it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_proven: Option<Unproven>,
    /// The newest minute of a pack that opened, and the last in which each node's name the app's log.
    newest_minute: u64,
    named_until: BTreeMap<u64, u64>,
    hole_after: bool,
    /// The nodes whose packs of the minute were at hand, and the voters its proof names.
    packs_from: BTreeSet<u64>,
    voters: BTreeSet<u64>,
    unread: Vec<NotUsed>,
    more_unread: usize,
    /// The first of the segments of the state's files that are neither in this node's store nor in
    /// its backup directory, and how many more are.
    missing_segments: Vec<String>,
    more_missing: usize,
    /// The build's time was over before they were looked for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    segments_unchecked: bool,
}

impl StateBuilt {
    /// It, with the segments that `looked` found missing. The state is written by now, so that a
    /// build whose time is over only leaves them out.
    fn with_segments(mut self, looked: Result<Vec<String>, ApiError>) -> Result<Self, ApiError> {
        let mut missing = match looked {
            Err(e) if e.code == BuildError::TooLong.code() => {
                self.segments_unchecked = true;
                Vec::new()
            }
            looked => looked?,
        };
        self.more_missing = missing.len().saturating_sub(MISSING_NAMED);
        missing.truncate(MISSING_NAMED);
        self.missing_segments = missing;
        Ok(self)
    }
}

/// A backup file that could not be used, and why.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct NotUsed {
    file: String,
    why: String,
}

impl From<Built> for StateBuilt {
    fn from(b: Built) -> Self {
        let files = b.unread.files.into_iter();
        let plan = b.plan;
        let of = plan.copy.manifest.of;
        Self {
            name: b.name,
            sha256: b.sha256,
            minute: plan.minute,
            founding: of.founding,
            group: of.group,
            term: plan.end.committed_leader_id().term,
            index: plan.end.index,
            at: plan.end_at,
            as_of: plan.as_of,
            later_index: plan.later,
            proven: plan.proven,
            not_proven: plan.not_proven,
            newest_minute: b.newest,
            named_until: b.named,
            hole_after: plan.hole_after,
            packs_from: plan.packs_of,
            voters: plan.voters,
            unread: files
                .map(|u| NotUsed {
                    file: u.file,
                    why: u.why,
                })
                .collect(),
            more_unread: b.unread.more,
            missing_segments: Vec::new(),
            more_missing: 0,
            segments_unchecked: false,
        }
    }
}

/// How the last build of an app's state on this node went, or that it runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BuildStatus {
    running: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    searching: bool,
    /// The minute asked for, and what else the caller named.
    minute: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    founding: Option<String>,
    /// Always there, but in the answer of an earlier release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unproven: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brought_back: Option<String>,
    started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    built: Option<StateBuilt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<ApiError>,
}

impl From<&Asked> for BuildStatus {
    fn from(asked: &Asked) -> Self {
        Self {
            running: true,
            searching: asked.searching,
            minute: asked.minute,
            founding: asked.founding.clone(),
            unproven: Some(asked.unproven),
            brought_back: asked.brought_back.clone(),
            started_at: asked.since,
            ended_at: None,
            built: None,
            error: None,
        }
    }
}

/// `details` of a refused build: what can be had instead.
#[derive(Debug, Default, Serialize, Deserialize)]
struct BuildRefused {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nearest: Option<Near>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    foundings: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    building: Option<String>,
}

impl From<BuildError> for ApiError {
    fn from(e: BuildError) -> Self {
        let status = match e.code() {
            "BACKUP_NOT_FOUND" => 404,
            "BAD_BACKUP" => 400,
            "NODE_STOPPING" => 503,
            "INTERNAL" => 500,
            _ => 409,
        };
        let refused = Self::new(status, e.code(), &e.to_string());
        let nearest = e.refusal().and_then(Refusal::nearest);
        let details = BuildRefused {
            nearest,
            foundings: match e.refusal() {
                Some(Refusal::Foundings(all)) => Some(all.clone()),
                _ => None,
            },
            building: match e {
                BuildError::Busy(app) => Some(app),
                _ => None,
            },
        };
        match serde_json::to_value(details) {
            Ok(serde_json::Value::Object(d)) if !d.is_empty() => refused.with_details(d.into()),
            _ => refused,
        }
    }
}

/// The memory this machine has free.
fn free_memory() -> Option<u64> {
    let said = std::fs::read_to_string("/proc/meminfo").ok()?;
    let free = said.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?;
    let kib: u64 = free.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// What a build may take: the memory free, and the disk where `to` lies, on which the node's own
/// groups write too.
fn room(to: &Path) -> Room {
    Room {
        memory: free_memory(),
        disk: backup_files::bytes_until_low(to),
    }
}

/// What `build` makes of the first of `dirs` with files to build `want` from. The next one is asked
/// only where a directory has nothing of the app, or of the founding that is named: any other
/// refusal is about the app's own files.
fn build_from<T>(
    dirs: &[PathBuf],
    want: &Want,
    build: impl Fn(&Path) -> Result<T, BuildError>,
) -> Result<T, BuildError> {
    let mut built = Err(BuildError::Refused {
        why: Refusal::None,
        unread: build::Unreads::default(),
    });
    for dir in dirs {
        let Err(BuildError::Refused { why, .. }) = &built else {
            break;
        };
        let others = matches!(why, Refusal::Foundings(_));
        if *why != Refusal::None && !(others && want.founding.is_some()) {
            break;
        }
        let next = build(dir);
        let nothing =
            matches!(&next, Err(BuildError::Refused { why, .. }) if *why == Refusal::None);
        // The foundings that can be named say more than that there is nothing.
        if !(others && nothing) {
            built = next;
        }
    }
    built
}

impl Node {
    pub(crate) fn built_dir(&self) -> PathBuf {
        self.config.data_dir.join(BUILT_DIR)
    }

    /// The folder in this node's backup directory to build `app` at `minute` from, of what was
    /// brought back for the request `id`; none without a backup directory.
    pub(crate) fn brought_back(
        &self,
        id: &str,
        app: &str,
        minute: u64,
    ) -> Result<Vec<PathBuf>, ApiError> {
        if !brought_back::is_id(id) {
            let why = "broughtBack is 1 to 64 letters, digits and hyphens";
            return Err(ApiError::bad_request("BAD_REQUEST", why));
        }
        let Some(dir) = &self.config.backup_dir else {
            return Ok(Vec::new());
        };
        let folder = brought_back::ready(dir, id, app, minute).ok_or_else(|| {
            ApiError::new(
                409,
                "NOT_BROUGHT_BACK",
                "the backups of this request are not all on this node, or are of another app or \
                 minute; nothing was built",
            )
        })?;
        Ok(vec![folder])
    }

    /// The state of `app_id` that was built here as `name`.
    pub(crate) fn built_state(&self, app_id: &str, name: &str) -> Result<Found, BackupError> {
        let found =
            off_workers(|| crate::backup::find(&self.built_dir(), &self.cluster_key, app_id, name));
        found.map_err(|e| match e {
            BackupError::NotFound(of) => BackupError::NotFound(format!(
                "{of} among the states built on this node, which are kept for {} hours; build it again",
                self.backup_limits().restore_files_kept_secs / 3600
            )),
            e => e,
        })
    }

    /// Builds the state `app` had at the minute wanted, from the files in the first of `dirs` that
    /// has any of the app, or of the founding wanted. Blocks, for minutes: the caller gives it a
    /// thread, which the node's stop ends unless it writes the file.
    pub(crate) fn build_state(
        &self,
        dirs: &[PathBuf],
        app: &str,
        want: &Want,
        brought_back: Option<String>,
    ) -> Result<StateBuilt, ApiError> {
        let asked = Asked {
            app: app.to_owned(),
            minute: want.minute,
            since: now_secs(),
            searching: false,
            founding: want.founding.clone(),
            unproven: want.unproven,
            brought_back,
        };
        let mut status = BuildStatus::from(&asked);
        let turn = self.builds.start(asked)?;
        let to = self.built_dir();
        // One that this node does not live to end is found as one that runs, and does not.
        build::keep_last(&to, &self.cluster_key, app, &status).map_err(BuildError::from)?;
        let release = self.own_release();
        let until = Instant::now() + Duration::from_secs(self.backup_limits().restore_build_secs);
        #[cfg(feature = "testing")]
        let until = crate::testing::build_until(&self.config.data_dir, until);
        let known = self.doubts_of(app);
        let built = build_from(dirs, want, |dir| {
            let build = Build {
                dir,
                cluster_key: &self.cluster_key,
                app,
                want,
                own: crate::RELEASE_VERSION,
                release: &release,
                node: self.config.node_id,
                to: &to,
                stopping: &self.stopping,
                until,
                known: &known,
            };
            build.run(&turn, room(&to))
        });
        if let Err(BuildError::Other(e)) = &built {
            debug!(app, "a build failed on this node: {e:#}");
        }
        let built = built.map(StateBuilt::from).map_err(ApiError::from);
        let built = built.and_then(|built| self.with_missing(app, built, until));
        match &built {
            Ok(b) => {
                info!(
                    app,
                    group = b.group,
                    index = b.index,
                    proven = b.proven,
                    "built the state an app had at a minute"
                );
            }
            Err(e) => warn!(app, code = %e.code, "the state an app had at a minute was not built"),
        }
        status.running = false;
        status.ended_at = Some(now_secs());
        status.built = built.as_ref().ok().cloned();
        status.error = built.as_ref().err().cloned();
        let kept = build::keep_last(&to, &self.cluster_key, app, &status);
        if let Err(e) = kept {
            let _before = self.unkept_builds().insert(app.to_owned(), status);
            let error_kind = e.downcast_ref::<std::io::Error>().map(std::io::Error::kind);
            warn!(app, ?error_kind, "how a build went was not kept");
        } else {
            let _before = self.unkept_builds().remove(app);
        }
        drop(turn);
        built
    }

    /// `built`, with the segments a restore of it would have to ask other nodes for.
    fn with_missing(
        &self,
        app: &str,
        built: StateBuilt,
        until: Instant,
    ) -> Result<StateBuilt, ApiError> {
        let found = (self.built_state(app, &built.name))
            .map_err(|e| BuildError::from(eyre::Report::from(e)))?;
        let go_on = || match () {
            () if self.stopping.is_cancelled() => Err(BuildError::Stopping.into()),
            () if Instant::now() >= until => Err(BuildError::TooLong.into()),
            () => Ok(()),
        };
        built.with_segments(self.segments_not_here(app, &found, go_on))
    }

    /// Has this node seem to build a state of `app` until the answer is dropped.
    #[cfg(feature = "testing")]
    pub fn hold_build(&self, app: &str) -> build::Turn<'_> {
        let asked = Asked {
            app: app.to_owned(),
            ..Asked::default()
        };
        self.builds.start(asked).expect("no other build")
    }

    /// How the last build of `app` on this node went; `None`: none is kept.
    pub(crate) fn build_status(&self, app: &str) -> eyre::Result<Option<BuildStatus>> {
        let now = self.builds.now();
        if let Some(asked) = now.as_ref().filter(|a| a.app == app) {
            return Ok(Some(asked.into()));
        }
        if let Some(status) = self.unkept_builds().get(app) {
            return Ok(Some(status.clone()));
        }
        let last: Option<BuildStatus> = build::last(&self.built_dir(), &self.cluster_key, app)?;
        Ok(last.map(|mut last| {
            if last.running {
                last.running = false;
                last.error = Some(BuildError::Stopping.into());
            }
            last
        }))
    }

    fn unkept_builds(&self) -> MutexGuard<'_, BTreeMap<String, BuildStatus>> {
        (self.unkept_builds.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// Removes what was built longer before `now` than the operator keeps it, but nothing of an app that is being
    /// built, restored or moved, and what a build left that this node did not live to end.
    pub fn sweep_built(&self, now: SystemTime) {
        let kept = Duration::from_secs(self.backup_limits().restore_files_kept_secs);
        let running = self.builds.now();
        let Ok(found) = std::fs::read_dir(self.built_dir()) else {
            return;
        };
        let own = running
            .as_ref()
            .map(|a| (a.app.clone(), build::scratch_of(&a.app)));
        for dir in found.flatten() {
            let name = dir.file_name().to_string_lossy().into_owned();
            if own
                .as_ref()
                .is_some_and(|(app, scratch)| [app, scratch].contains(&&name))
            {
                continue;
            }
            if name.starts_with('.') && name.ends_with(build::SCRATCH) {
                if let Err(e) = std::fs::remove_dir_all(dir.path()) {
                    warn!(error_kind = ?e.kind(), "what a build left was not removed");
                }
                continue;
            }
            let aside = self
                .built_dir()
                .join(format!(".{name}.old{}", build::SCRATCH));
            // Held so that no restore begins between the look and the renames. Deleting a large
            // file takes long, and others wait for this.
            let moving = self.moving.lock().unwrap_or_else(PoisonError::into_inner);
            if !moving.contains(&name) && !self.is_moved_or_restored(&name) {
                set_older_aside(&dir.path(), &aside, &name, (now, kept));
            }
            drop(moving);
            if let Err(e) = std::fs::remove_dir_all(&aside) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!(app = %name, error_kind = ?e.kind(), "a built state was not removed");
                }
            }
        }
    }

    fn is_moved_or_restored(&self, app: &str) -> bool {
        let record = self.tenant_app(app);
        let record = record.or_else(|| self.sys(|s| s.apps.records.get(app).cloned()));
        record.is_some_and(|a| {
            a.moving.is_some() || a.restore.is_some_and(|restore| !restore.awaits_backup())
        })
    }
}

/// Moves the files in `dir`, of `app`, that are written longer than `kept` before `now` to `aside`,
/// and removes `dir` without any.
fn set_older_aside(dir: &Path, aside: &Path, app: &str, (now, kept): (SystemTime, Duration)) {
    let Ok(files) = std::fs::read_dir(dir) else {
        return;
    };
    let mut left = false;
    for file in files.flatten() {
        let written = file.metadata().and_then(|m| m.modified()).ok();
        let age = written.and_then(|at| now.duration_since(at).ok());
        if age.is_none_or(|age| age < kept) {
            left = true;
        } else if let Err(e) = std::fs::create_dir_all(aside)
            .and_then(|()| std::fs::rename(file.path(), aside.join(file.file_name())))
        {
            left = true;
            warn!(app, error_kind = ?e.kind(), "a built state was not removed");
        }
    }
    if !left {
        let _gone = std::fs::remove_dir(dir);
    }
}

/// A refusal of each code a build ends with.
#[cfg(test)]
pub(crate) fn refusals() -> Vec<ApiError> {
    use crate::backup::build::Unreads;

    let near = Near {
        before: Some(3),
        after: None,
    };
    let unread = Unreads::default;
    let foundings = ["f0".to_owned(), "f1".to_owned()].into();
    let refused = [
        Refusal::None,
        Refusal::Foundings(foundings),
        Refusal::NotNamed(near),
        Refusal::FurtherBefore {
            file: "pieces/3.2.x.pack".into(),
            than: "pieces/4.1.x.pack".into(),
            near,
        },
        Refusal::BetweenGroups(near),
        Refusal::Gap { after: 9, near },
        Refusal::NotProven {
            why: Unproven::ReplicasDiffer,
            near,
        },
        Refusal::OtherDigestVersion { version: 9, near },
        Refusal::Contradiction { what: "x", near },
    ];
    let refused = refused.into_iter().map(|why| BuildError::Refused {
        why,
        unread: unread(),
    });
    let others = [
        BuildError::Busy("app".into()),
        BuildError::TooLarge {
            what: "memory",
            need: 2,
            room: 1,
            unread: unread(),
        },
        BuildError::Newer {
            why: "x".into(),
            without: Refusal::Gap { after: 9, near },
            unread: unread(),
        },
        BuildError::NoOther {
            without: Refusal::NotNamed(near),
            unread: unread(),
        },
        BuildError::NotTheState {
            index: 9,
            what: "x",
            others: String::new(),
            unread: unread(),
        },
        BuildError::Stopping,
        BuildError::TooLong,
        BuildError::Inside,
        BuildError::Other(eyre::eyre!("x")),
    ];
    refused.chain(others).map(ApiError::from).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_refusal_has_its_status_and_names_what_can_be_had_instead() {
        let near = json!({ "nearest": { "before": 3, "after": null } });
        let none = json!(null);
        let foundings = json!({ "foundings": ["f0", "f1"] });
        let all = refusals();
        let said: Vec<_> = (all.iter())
            .map(|e| (e.status, e.code.as_str(), &*e.details))
            .collect();
        assert_eq!(
            said,
            [
                (404, "BACKUP_NOT_FOUND", &none),
                (409, "FOUNDING_NOT_CLEAR", &foundings),
                (409, "MINUTE_NOT_BACKED_UP", &near),
                (409, "MINUTE_NOT_BACKED_UP", &near),
                (409, "APP_BETWEEN_GROUPS", &near),
                (409, "BACKUP_GAP", &near),
                (409, "NOT_PROVEN", &near),
                (409, "OTHER_DIGEST_VERSION", &near),
                (400, "BAD_BACKUP", &near),
                (409, "BUILD_IN_PROGRESS", &json!({ "building": "app" })),
                (409, "BUILD_TOO_LARGE", &none),
                (409, "BACKUP_FROM_NEWER_RELEASE", &near),
                (400, "BAD_BACKUP", &near),
                (400, "BAD_BACKUP", &none),
                (503, "NODE_STOPPING", &none),
                (409, "BUILD_TOO_LONG", &none),
                (500, "INTERNAL", &none),
                (500, "INTERNAL", &none),
            ]
        );
    }

    #[test]
    fn a_build_that_runs_says_all_that_was_asked_for() {
        let mut asked = Asked {
            minute: 7,
            ..Asked::default()
        };
        let plain = json!({ "running": true, "minute": 7, "unproven": false, "startedAt": 0 });
        assert_eq!(json!(BuildStatus::from(&asked)), plain);
        asked.founding = Some("f".into());
        asked.unproven = true;
        asked.brought_back = Some("r-1".into());
        let mut all = plain;
        all["founding"] = json!("f");
        all["unproven"] = json!(true);
        all["broughtBack"] = json!("r-1");
        assert_eq!(json!(BuildStatus::from(&asked)), all);
    }

    #[test]
    fn a_state_that_was_written_is_answered_also_when_the_time_is_over() {
        let built = || {
            serde_json::from_value::<StateBuilt>(json!({
                "name": "n", "sha256": "s", "minute": 1, "founding": "f", "group": 5, "term": 1,
                "index": 9, "at": 70, "asOf": 100, "proven": true, "newestMinute": 2,
                "namedUntil": { "1": 2 }, "holeAfter": false, "packsFrom": [1], "voters": [1],
                "unread": [], "moreUnread": 0, "missingSegments": [], "moreMissing": 0,
            }))
            .unwrap()
        };
        let late = built().with_segments(Err(BuildError::TooLong.into()));
        let late = json!(late.unwrap());
        assert_eq!(late["segmentsUnchecked"], true);
        assert_eq!(late["missingSegments"], json!([]));
        let whole = json!(built().with_segments(Ok(vec!["a".into()])).unwrap());
        assert_eq!(
            (&whole["missingSegments"], whole.get("segmentsUnchecked")),
            (&json!(["a"]), None)
        );
        let e = built().with_segments(Err(BuildError::Stopping.into()));
        assert_eq!(e.unwrap_err().code, "NODE_STOPPING");
    }

    #[test]
    fn a_directory_is_asked_only_for_what_the_one_before_it_has_nothing_of() {
        let foundings = |f: &str| Err(Refusal::Foundings([f.to_owned()].into()));
        let gap = Err(Refusal::Gap {
            after: 9,
            near: Near::default(),
        });
        let from = |said: &[Result<u8, Refusal>], founding: Option<&str>| {
            let dirs: Vec<_> = (0..said.len()).map(|n| n.to_string().into()).collect();
            let want = Want {
                minute: 1,
                founding: founding.map(str::to_owned),
                unproven: false,
            };
            let build = |dir: &Path| {
                let n: usize = dir.to_str().unwrap().parse().unwrap();
                said[n].clone().map_err(|why| BuildError::Refused {
                    why,
                    unread: build::Unreads::default(),
                })
            };
            build_from(&dirs, &want, build).map_err(|e| e.refusal().unwrap().clone())
        };
        let none = || Err(Refusal::None);
        assert_eq!(from(&[Ok(0), Ok(1)], None), Ok(0));
        assert_eq!(from(&[none(), Ok(1)], None), Ok(1));
        assert_eq!(from(&[none(), gap.clone()], None), gap);
        assert_eq!(from(&[gap.clone(), Ok(1)], None), gap);
        assert_eq!(from(&[foundings("a"), Ok(1)], None), foundings("a"));
        assert_eq!(from(&[foundings("a"), Ok(1)], Some("b")), Ok(1));
        assert_eq!(from(&[foundings("a"), none()], Some("b")), foundings("a"));
    }

    #[test]
    fn a_build_knows_the_disk_it_writes_to() {
        let dir = tempfile::tempdir().unwrap();
        let room = |at: &Path| room(at).disk;
        assert!(room(dir.path()).is_some() && room(&dir.path().join("none")).is_none());
    }

    #[test]
    fn the_free_memory_of_this_machine_is_known() {
        assert_eq!(free_memory().is_some(), cfg!(target_os = "linux"));
        assert!(free_memory().is_none_or(|free| free > 1024 * 1024));
    }
}
