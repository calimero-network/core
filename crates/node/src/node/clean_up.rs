//! The clean-up of a node's own packs, full copies and whole states of apps, once a
//! program has them elsewhere: it lists the backup directory for the rule of
//! [`crate::backup::clean_up`] and deletes what that lets go.
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/operator/#backups)

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calimero_log::{Comparison, GroupId, DIGEST_VERSION};
use tracing::{info, warn};

mod elsewhere;

pub(crate) use elsewhere::BASES_PER_ASK;

use super::backup_files::disk_is_short;
use super::difference::Found;
use super::{off_workers, seal_wait, Listed, Node};
use crate::backup::build::PIECES;
use crate::backup::chain::proves;
use crate::backup::clean_up::{App, File, FullCopy, Keeper, Listing, Pack, Proven, Row, State};
use crate::backup::copy::{self, CopyManifest, PROOF_SUFFIX};
use crate::backup::pack::{self, History, Proof};
use crate::backup::uploads::{remove, Uploads};
use crate::backup::{
    self, FileStamp, SegmentHash, SegmentsKept, MANIFEST_SUFFIX, RELIST_AFTER, SEGMENTS,
};
use crate::system::backup_limits::BackupLimits;
use crate::types::now_secs;

/// How long before the time it gives a full copy's state may have been taken, beside the time its
/// file takes.
const TAKEN_WITHIN_SECS: u64 = 3600;
/// How far the wall clock may go from the time that passed between two looks. Past it the clock was
/// set, and the ages of the files say nothing.
const CLOCK_SET_BY_SECS: u64 = 300;

/// What this node knows of its packs and full copies between two looks.
pub(crate) struct CleanUp {
    begun: Instant,
    /// When it looked last, since `begun`.
    looked: Mutex<Option<Duration>>,
    clock: Mutex<Clock>,
    seen: Mutex<Seen>,
    /// By app, what the last look says of its files' bytes, until a backup pass takes it.
    kept: Mutex<BTreeMap<String, SegmentsKept>>,
    /// Whether the log says that the disk is short.
    disk_is_short: AtomicBool,
    /// The apps that were deleted long enough ago, with the organization of each.
    gone: Mutex<BTreeMap<String, String>>,
    /// The apps whose files this node deletes now by what another one told of its own.
    leaving: Mutex<BTreeSet<String>>,
    /// Held while the row of the apps with backups here is edited, as a backup pass does too.
    noting: Mutex<()>,
    /// Held while this node tells another of its bases.
    telling: tokio::sync::Mutex<()>,
}

impl Default for CleanUp {
    fn default() -> Self {
        Self {
            begun: Instant::now(),
            looked: Mutex::default(),
            clock: Mutex::default(),
            seen: Mutex::default(),
            kept: Mutex::default(),
            disk_is_short: AtomicBool::default(),
            gone: Mutex::default(),
            leaving: Mutex::default(),
            noting: Mutex::default(),
            telling: tokio::sync::Mutex::default(),
        }
    }
}

/// What tells that the wall clock was set. Both durations are since the clean-up began.
#[derive(Default)]
struct Clock {
    /// When it was read last, and what it said, Unix seconds.
    read: Option<(Duration, u64)>,
    /// When it was last found to be set.
    set: Option<Duration>,
}

/// What a file held when it was as its stamp says; `None`: it does not read whole.
type Read<T> = (FileStamp, Option<Arc<[T]>>);

/// What was read of the files in the directory, so that none is read again unchanged.
#[derive(Default)]
struct Seen {
    /// By name.
    packs: HashMap<String, Read<Row>>,
    /// By path in the directory: the segments a copy lists.
    copies: HashMap<String, Read<SegmentHash>>,
    /// The logs the rows name, each once.
    logs: BTreeSet<Arc<History>>,
}

/// This process did not read the file as it is now.
struct Unread;

impl Seen {
    fn log(&mut self, of: &History) -> Arc<History> {
        if let Some(known) = self.logs.get(of) {
            return Arc::clone(known);
        }
        let new = Arc::new(of.clone());
        let _new = self.logs.insert(Arc::clone(&new));
        new
    }

    /// What the pack `name` in `dir` says of each app; `None` when it does not read.
    fn pack(&mut self, dir: &Path, key: &[u8; 32], name: &str) -> Option<Arc<[Row]>> {
        let stamp = backup::stamp(dir.join(PIECES).join(name))?;
        if let Some((_, rows)) = self.packs.get(name).filter(|(then, _)| *then == stamp) {
            return rows.clone();
        }
        let rows = self.rows_of(&stamp.0, key, name).inspect_err(|e| {
            let error_kind = crate::log_safe::kind(e.as_ref());
            warn!(pack = %name, %error_kind, "a pack does not read, and stays");
        });
        let rows = rows.ok();
        let _before = self.packs.insert(name.to_owned(), (stamp, rows.clone()));
        rows
    }

    fn rows_of(&mut self, path: &Path, key: &[u8; 32], name: &str) -> eyre::Result<Arc<[Row]>> {
        let file = std::io::BufReader::new(std::fs::File::open(path)?);
        let pack = pack::Pack::open(file, key, name, crate::RELEASE_VERSION)?;
        let rows = (0..pack.apps()).map(|n| {
            let row = pack.row(n)?;
            let last = (row.pieces.last().map(|p| p.last)).or(row.committed);
            let proof = row
                .proof
                .as_ref()
                .filter(|p| p.digest_version == DIGEST_VERSION);
            Ok(Row {
                of: self.log(&row.of),
                index: last.map_or(0, |l| l.index),
                has_entries: !row.pieces.is_empty(),
                confirmed_at: row.confirmed_at,
                proof: proof.map(|p| proven_at(p, p.at.index)),
                doubt: row.doubt,
            })
        });
        rows.collect()
    }

    /// The segments the copy at `path` lists, `None` when it did not read back.
    fn copy(&self, dir: &Path, path: &str) -> Result<Option<Arc<[SegmentHash]>>, Unread> {
        let stamp = backup::stamp(dir.join(path)).ok_or(Unread)?;
        let known = self.copies.get(path).filter(|(then, _)| *then == stamp);
        known.map(|(_, segments)| segments.clone()).ok_or(Unread)
    }
}

const fn proven_at(proof: &Proof, index: u64) -> Proven {
    Proven {
        index,
        decided_at: proof.decided_at,
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A time, Unix seconds, that the state of a full copy was taken after, unless nothing changed since:
/// it says when the app still had it, which is once its rows were read.
fn taken_after(copy: &CopyManifest) -> u64 {
    let read_for = seal_wait(Some(copy.state_bytes)).as_secs();
    copy.known_at().saturating_sub(TAKEN_WITHIN_SECS + read_for)
}

/// The files the copy or state `path` consists of, the one that says what it is last.
fn parts(path: &str) -> [String; 3] {
    [
        path.to_owned(),
        format!("{path}{PROOF_SUFFIX}"),
        format!("{path}{MANIFEST_SUFFIX}"),
    ]
}

/// Deletes the files `gone` of `dir`, each with what is beside it.
fn remove_all(dir: &Path, gone: &BTreeSet<String>) -> eyre::Result<()> {
    let mut dirs = BTreeSet::new();
    // The manifests last: one alone still says what was there.
    for manifests in [false, true] {
        for path in gone {
            let Some((at, _)) = path.split_once('/') else {
                continue;
            };
            let parts = if at == PIECES {
                vec![path.clone()]
            } else {
                parts(path).to_vec()
            };
            let of_now = |p: &&String| p.ends_with(MANIFEST_SUFFIX) == manifests;
            for part in parts.iter().filter(of_now) {
                remove(&dir.join(part))?;
            }
            let _new = dirs.insert(at);
        }
        for at in &dirs {
            backup::sync_dir(&dir.join(at))?;
        }
    }
    Ok(())
}

impl Node {
    /// Deletes this node's packs, full copies and whole states of apps that are uploaded and that a
    /// newer full copy, its own or that of the app's present leader, makes unnecessary, and those of
    /// apps deleted long enough ago. Looks every ten minutes. Answers how many went.
    ///
    /// # Errors
    /// The directory does not list, or a file does not go.
    pub async fn clean_up_backups(&self) -> eyre::Result<usize> {
        let Some(dir) = &self.config.backup_dir else {
            return Ok(0);
        };
        let _no_copy_is_written = self.pieces.copying.lock().await;
        let founding = self
            .founding_id()
            .filter(|_| self.backs_apps_up_in_pieces());
        let Some(founding) = founding else {
            return Ok(0);
        };
        // Once something is uploaded, the first look is at once.
        if !self.uploads().is_some_and(|u| u.has_any()) || !self.looks_again()? {
            return Ok(0);
        }
        // A node that was down may know a shorter time than the operator set meanwhile.
        if !self.sys_fresh().await {
            return Ok(0);
        }
        let limits = self.backup_limits();
        self.find_gone(&founding, limits)?;
        let gone = self.clean_up_in(dir, &founding, limits).await?;
        self.note_gone(&self.apps_here(dir)?, &founding)?;
        Ok(gone)
    }

    /// Whether another look is due, and the clock was not set since the last.
    fn looks_again(&self) -> eyre::Result<bool> {
        let every = self.orphan_age().min(RELIST_AFTER);
        let (passed, _) = self.clean_up_clock();
        {
            let mut looked = lock(&self.clean_up.looked);
            if looked.is_some_and(|then| passed.saturating_sub(then) < every) {
                return Ok(false);
            }
            *looked = Some(passed);
        }
        self.clock_is_steady()
    }

    /// Whether the wall clock was not set since this was asked last.
    fn clock_is_steady(&self) -> eyre::Result<bool> {
        let (passed, wall) = self.clean_up_clock();
        let mut clock = lock(&self.clean_up.clock);
        let as_expected = |(then, wall_then): (Duration, u64)| {
            let since = passed.saturating_sub(then).as_secs();
            let by_wall = wall.checked_sub(wall_then);
            by_wall.is_some_and(|w| w.abs_diff(since) <= CLOCK_SET_BY_SECS)
        };
        let steady = clock.read.replace((passed, wall)).is_none_or(as_expected);
        if !steady {
            clock.set = Some(passed);
            drop(clock);
            warn!("the clock was set: no uploaded backup is deleted until the next look");
            self.forget_when_gone()?;
        }
        Ok(steady)
    }

    /// The backup limits the operator set, as this node knows them now.
    pub(super) fn backup_limits(&self) -> BackupLimits {
        self.sys(|s| s.fleet.quotas.backup_limits())
    }

    /// The wall clock's time, Unix seconds, or 0 for as long after it was set as a file that was brought
    /// back stays: until then it does not say how long one has been here.
    fn now_for_ages(&self, limits: BackupLimits) -> u64 {
        let (passed, wall) = self.clean_up_clock();
        let set = lock(&self.clean_up.clock).set;
        let lately = |at| passed.saturating_sub(at).as_secs() < limits.restore_files_kept_secs;
        if set.is_some_and(lately) {
            0
        } else {
            wall
        }
    }

    /// What the last look says of `app`'s files' bytes, once.
    pub(super) fn segments_kept(&self, app: &str) -> Option<SegmentsKept> {
        lock(&self.clean_up.kept).remove(app)
    }

    /// What the uploader says; `None` where the node is told of none.
    pub(super) fn uploads(&self) -> Option<Uploads> {
        let state = self.config.backup_upload_state.as_deref()?;
        let url = self.config.backup_upload_url.as_deref();
        Some(Uploads::read(state, url))
    }

    /// Answers how many files went.
    async fn clean_up_in(
        &self,
        dir: &Path,
        founding: &str,
        limits: BackupLimits,
    ) -> eyre::Result<usize> {
        let is_short = off_workers(|| disk_is_short(dir));
        let is_told = (self.clean_up.disk_is_short).swap(is_short, Ordering::Relaxed);
        if is_short && !is_told {
            warn!("the backup disk is nearly full: uploaded backups of the last days go once a newer full copy replaces them");
        }
        let mut listing = self.judged(dir, founding, None, is_short, limits).await?;
        let first: BTreeSet<String> = listing.may_go().into_iter().map(str::to_owned).collect();
        let mut gone = BTreeSet::new();
        if !first.is_empty() {
            let looked = self.look_again(dir, founding, &listing, &first).await;
            lock(&self.clean_up.leaving).clear();
            (listing, gone) = looked?;
        }
        self.note_kept(dir, &listing, &gone);
        Ok(gone.len())
    }

    /// The backup directory as it is now, once each base was read that something may go by; or what is
    /// in it `of` these apps, once each of their bases was.
    async fn judged(
        &self,
        dir: &Path,
        founding: &str,
        of: Option<&[String]>,
        disk_is_short: bool,
        limits: BackupLimits,
    ) -> eyre::Result<Listing> {
        loop {
            let mut listing = off_workers(|| self.list_backups(dir, founding, of, true, limits))?;
            listing.disk_is_short = disk_is_short;
            if of.is_none() {
                self.ask_others(&mut listing).await;
            }
            self.judge_groups(&mut listing).await;
            // Reading one may take long: all is listed again after it.
            let none_goes = of.is_none() && listing.may_go().is_empty();
            if none_goes || off_workers(|| self.read_bases(dir, &listing))? {
                return Ok(listing);
            }
        }
    }

    /// Judges all anew, and deletes those of `first` that may still go, while no app with entries in
    /// one is restored, moved or built here. Answers what it judged by, and the names of what went.
    async fn look_again(
        &self,
        dir: &Path,
        founding: &str,
        before: &Listing,
        first: &BTreeSet<String>,
    ) -> eyre::Result<(Listing, BTreeSet<String>)> {
        #[cfg(feature = "testing")]
        crate::testing::park_clean_up(&self.config.data_dir, 0).await;
        let apps = before.apps_in(first);
        let me = self.this.lock().ok().and_then(|w| w.upgrade());
        // Until all is gone: a restore, a move or a build that began now would miss what it chose.
        let claims: BTreeMap<&String, _> = (apps.iter())
            .filter_map(|app| Some((app, me.as_ref()?.begin_move(app)?)))
            .collect();
        let led = |app: &&String| {
            let of = before.apps.get(*app);
            of.is_some_and(|of| of.keeper == Keeper::This)
        };
        // Before the others are asked again.
        *lock(&self.clean_up.leaving) = apps.iter().filter(|a| !led(a)).cloned().collect();
        let groups = apps.iter().filter(led).map(|app| before.apps[app].group);
        let agreed = self.agreed(&groups.collect()).await;
        let mut listing =
            off_workers(|| self.list_backups(dir, founding, None, false, before.limits))?;
        listing.disk_is_short = before.disk_is_short;
        self.ask_others(&mut listing).await;
        self.judge_groups(&mut listing).await;
        #[cfg(feature = "testing")]
        crate::testing::park_clean_up(&self.config.data_dir, 1).await;
        let building = self.builds.now();
        listing.built = building.as_ref().map(|b| b.app.clone());
        for app in &apps {
            let Some(of) = listing.apps.get_mut(app) else {
                continue;
            };
            let same = |now: App| {
                let kept_by = |of: &App| std::mem::discriminant(&of.keeper);
                (now.group, kept_by(&now)) == (of.group, kept_by(of))
                    && !now.held
                    && now.doubts == of.doubts
            };
            of.held |= !claims.contains_key(app)
                || (of.keeper == Keeper::This && !agreed.contains(&of.group))
                || !self.standing_of(app).is_some_and(same);
        }
        let gone = (listing.may_go().into_iter()).filter(|path| first.contains(*path));
        let gone: BTreeSet<String> = gone.map(str::to_owned).collect();
        // Reading and asking may have taken long.
        if !self.clock_is_steady()? {
            return Ok((listing, BTreeSet::new()));
        }
        if !gone.is_empty() {
            off_workers(|| remove_all(dir, &gone))?;
            info!(
                backups = gone.len(),
                "deleted uploaded packs and full copies that newer full copies replace"
            );
        }
        drop((building, claims));
        Ok((listing, gone))
    }

    /// Those of `groups`, led here, whose every other voter just told the digest this node has. What
    /// one told earlier in the term does not count: its state may differ since.
    async fn agreed(&self, groups: &BTreeSet<GroupId>) -> BTreeSet<GroupId> {
        let compared = self.compare_digests_of(Some(groups)).await;
        let agrees = |c: &&super::digests::Compared| matches!(c.outcome, Comparison::Agree { .. });
        let agree: HashSet<_> = (compared.iter().filter(agrees))
            .map(|c| (c.group, c.peer))
            .collect();
        let all_agree = |group: &GroupId| {
            let status = self.app_group(*group).map(|g| g.status());
            status.filter(|s| s.is_leader).is_some_and(|s| {
                let mut others = s.voters.iter().filter(|id| **id != self.config.node_id);
                others.all(|peer| agree.contains(&(*group, *peer)))
            })
        };
        groups.iter().copied().filter(all_agree).collect()
    }

    /// Reads each base of `listing` that this process did not read as it is now. Answers whether
    /// there was none.
    fn read_bases(&self, dir: &Path, listing: &Listing) -> eyre::Result<bool> {
        let mut none = true;
        for base in listing.bases() {
            let path = &base.file.name;
            if lock(&self.clean_up.seen).copy(dir, path).is_ok() {
                continue;
            }
            none = false;
            let Some(stamp) = backup::stamp(dir.join(path)) else {
                continue;
            };
            let read = self.segments_in(dir, &base.of.app, path);
            eyre::ensure!(!self.stopping.is_cancelled(), "the node stops");
            let read = read.inspect_err(|e| {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(app = %base.of.app, copy = %path, %error_kind, "a full copy does not read back: nothing is deleted on its account");
            });
            let read = (stamp, read.ok());
            let _before = (lock(&self.clean_up.seen).copies).insert(path.clone(), read);
        }
        Ok(none)
    }

    /// The segments the copy at `path` lists, which is read to its end.
    fn segments_in(&self, dir: &Path, app: &str, path: &str) -> eyre::Result<Arc<[SegmentHash]>> {
        let key = &self.cluster_key;
        let name = path.strip_prefix(app).and_then(|n| n.strip_prefix('/'));
        let name = name.ok_or_else(|| eyre::eyre!("a full copy lies elsewhere"))?;
        let manifest = copy::Copy::look(dir, key, app, name, crate::RELEASE_VERSION)?;
        let manifest = manifest.ok_or_else(|| eyre::eyre!("a full copy is another file"))?;
        let portable = calimero_log::portable_rows(key, manifest.of.group);
        let copy = copy::Copy {
            path: dir.join(path),
            name: name.to_owned(),
            manifest,
        };
        let mut all = HashSet::new();
        let _rows = copy.rows(key, |k, v| {
            eyre::ensure!(!self.stopping.is_cancelled(), "the node stops");
            for hash in super::recovery_disk::segments_of_row(&portable(k, &v))? {
                let _new = all.insert(SegmentHash::try_from(hash)?);
            }
            Ok(())
        })?;
        Ok(all.into_iter().collect())
    }

    /// The file `path` in `dir`, which consists of `parts`.
    fn file_in(
        &self,
        dir: &Path,
        uploads: &Uploads,
        name: String,
        parts: &[String],
        written: u64,
    ) -> std::io::Result<File> {
        let (uploaded, arrived) = uploads.has_parts(dir, parts)?;
        #[cfg(feature = "testing")]
        let arrived = crate::testing::clean_up_arrival(&self.config.data_dir, arrived);
        Ok(File {
            name,
            uploaded,
            arrived,
            written,
        })
    }

    /// The apps with a directory in `dir` or something in a pack there, as of the last listing.
    fn apps_here(&self, dir: &Path) -> std::io::Result<BTreeSet<String>> {
        let mut apps: BTreeSet<String> = backup::app_names(dir)?.into_iter().collect();
        apps.extend((lock(&self.clean_up.seen).logs.iter()).map(|log| log.app.clone()));
        Ok(apps)
    }

    /// The backup directory as it is now, or what is in it `of` these apps. A copy this process did
    /// not read counts as whole only with `unread_is_whole`: nothing may go by that before it is read.
    fn list_backups(
        &self,
        dir: &Path,
        founding: &str,
        of: Option<&[String]>,
        unread_is_whole: bool,
        limits: BackupLimits,
    ) -> eyre::Result<Listing> {
        let uploads = self.uploads();
        let uploads = uploads.ok_or_else(|| eyre::eyre!("the node is told of no uploader"))?;
        let mut seen = lock(&self.clean_up.seen);
        let seen = &mut *seen;
        let mut listing = Listing {
            now: self.now_for_ages(limits),
            limits,
            disk_is_short: false,
            built: None,
            founding: founding.to_owned(),
            apps: BTreeMap::new(),
            copies: Vec::new(),
            states: Vec::new(),
            packs: Vec::new(),
        };
        let names = backup::names(&dir.join(PIECES))?;
        let there: HashSet<&str> = names.iter().map(String::as_str).collect();
        seen.packs.retain(|name, _| there.contains(name.as_str()));
        seen.logs.retain(|log| Arc::strong_count(log) > 1);
        for name in &names {
            let parsed = pack::parse_name(name);
            let rows = parsed.and_then(|_| seen.pack(dir, &self.cluster_key, name));
            let (Some((minute, _)), Some(rows)) = (parsed, rows) else {
                continue;
            };
            let path = format!("{PIECES}/{name}");
            let parts = [path.clone()];
            listing.packs.push(Pack {
                file: self.file_in(dir, &uploads, path, &parts, minute * 60)?,
                minute,
                rows,
            });
        }
        let apps = match of {
            Some(apps) => apps.iter().cloned().collect(),
            None => {
                let mut apps: BTreeSet<String> = backup::app_names(dir)?.into_iter().collect();
                apps.extend(seen.logs.iter().map(|log| log.app.clone()));
                apps
            }
        };
        let known = |app: String| self.standing_of(&app).map(|of| (app, of));
        listing.apps = apps.into_iter().filter_map(known).collect();
        let apps: Vec<String> = listing.apps.keys().cloned().collect();
        for app in &apps {
            for name in copy::names(&dir.join(app))? {
                let path = format!("{app}/{name}");
                let file =
                    |written| self.file_in(dir, &uploads, path.clone(), &parts(&path), written);
                let own = crate::RELEASE_VERSION;
                match copy::Copy::look(dir, &self.cluster_key, app, &name, own) {
                    Ok(Some(manifest)) => {
                        let whole = match seen.copy(dir, &path) {
                            Ok(Some(segments)) => self.has_segments(dir, &uploads, app, &segments),
                            Ok(None) => false,
                            // A deletion cut short may have left what is beside it.
                            Err(Unread) => unread_is_whole && dir.join(&path).is_file(),
                        };
                        listing.copies.push(FullCopy {
                            file: file(manifest.known_at())?,
                            of: seen.log(&manifest.of),
                            index: manifest.last.index,
                            at: taken_after(&manifest),
                            whole,
                            proof: self.proof_of_copy(&dir.join(app), &name, &manifest),
                        });
                    }
                    Ok(None) => {
                        let at = dir.join(app);
                        let read = backup::read_manifest(&at, &self.cluster_key, app, &name);
                        let Ok(Some(manifest)) = read else { continue };
                        listing.states.push(State {
                            file: file(manifest.written_at)?,
                            app: app.clone(),
                            group: manifest.group,
                            index: manifest.index,
                        });
                    }
                    // Not listed, so it stays.
                    Err(_unread) => {}
                }
            }
        }
        seen.copies.retain(|path, _| dir.join(path).is_file());
        Ok(listing)
    }

    /// Where the proof beside the copy `name` in `app_dir` proves it, if that is one this release
    /// reads.
    fn proof_of_copy(&self, app_dir: &Path, name: &str, copy: &CopyManifest) -> Option<Proven> {
        let same = |version| version == DIGEST_VERSION;
        let proof = copy::proof_of(app_dir, &self.cluster_key, &copy.of.app, name);
        let proof =
            (proof.ok()?).filter(|p| same(p.digest_version) && same(copy.digest_version))?;
        Some(proven_at(&proof, proves(&proof, copy)?))
    }

    /// Whether every one of `segments` of `app` is in `dir` and uploaded.
    fn has_segments(
        &self,
        dir: &Path,
        uploads: &Uploads,
        app: &str,
        segments: &[SegmentHash],
    ) -> bool {
        let key = backup::file_key(&self.cluster_key, app);
        let at = dir.join(app).join(SEGMENTS);
        let has = |s: &SegmentHash| {
            let path = at.join(backup::segment_name(&key, &s.to_string()));
            uploads.has_segment(&path).unwrap_or(false)
        };
        segments.iter().all(has)
    }

    /// Holds each app whose replicas have different states until the operator decided which was right,
    /// and each of which that is not known. One in a group the app left voids its proofs since. An app
    /// another node leads is judged by root, read after that node told of its base.
    async fn judge_groups(&self, listing: &mut Listing) {
        let mut root = None;
        // Each would wait as long again for a root that does not answer, however many apps there are.
        let mut behind = false;
        for (name, app) in listing.apps.iter_mut().filter(|(_, app)| !app.held) {
            if matches!(app.keeper, Keeper::Leader(None) | Keeper::Nobody(_)) {
                continue;
            }
            if behind {
                app.held = true;
                continue;
            }
            let state = if app.keeper == Keeper::This {
                self.difference_state(name, app.group, root).await
            } else {
                self.recorded_difference(name, app.group, root).await
            };
            root = root.or(state.root_index);
            behind = state.found == Found::NotKnown && state.root_index.is_none();
            app.held = !matches!(state.found, Found::Never | Found::Closed { .. });
        }
    }

    /// The time since this node began, and the wall clock's, Unix seconds.
    fn clean_up_clock(&self) -> (Duration, u64) {
        let (passed, wall) = (self.clean_up.begun.elapsed(), now_secs());
        #[cfg(feature = "testing")]
        let (passed, wall) = {
            let (ahead, set_by) = crate::testing::clean_up_clock_of(&self.config.data_dir);
            (
                passed + ahead,
                (wall + ahead.as_secs()).saturating_add_signed(set_by),
            )
        };
        (passed, wall)
    }

    /// `app` as its records have it now; `None` if there are none and it was not deleted long ago.
    fn standing_of(&self, app: &str) -> Option<App> {
        let records = self.records_of(app);
        let Some(group) = records.first().map(|r| r.group) else {
            return (lock(&self.clean_up.gone).contains_key(app)).then(|| App {
                keeper: Keeper::Nobody(false),
                group: 0,
                held: false,
                doubts: Vec::new(),
            });
        };
        let ours = |g| self.still_ours(&Listed::App(app.to_owned(), g), false)();
        let doubts = self.doubts_of(app).into_iter().map(|(of, d)| (of, Some(d)));
        Some(App {
            keeper: if self.app_group(group).is_some_and(ours) {
                Keeper::This
            } else {
                Keeper::Leader(None)
            },
            group,
            held: (records.iter()).any(|r| r.restore.is_some() || r.moving.is_some()),
            doubts: doubts.collect(),
        })
    }

    /// Notes for the next backup pass which bytes of files the apps' backups left here may list.
    fn note_kept(&self, dir: &Path, listing: &Listing, gone: &BTreeSet<String>) {
        let seen = lock(&self.clean_up.seen);
        let mut kept = BTreeMap::new();
        for base in listing.bases() {
            let app = &base.of.app;
            let left = |c: &&FullCopy| c.of.app == *app && !gone.contains(&c.file.name);
            let copies: Vec<u64> = listing.copies.iter().filter(left).map(|c| c.at).collect();
            // One that did not read may list any, and a whole state does not say when it was taken.
            let all = copy::names(&dir.join(app)).is_ok_and(|names| names.len() == copies.len());
            if let (true, Some(oldest), Ok(Some(segments))) = (
                all,
                copies.into_iter().min(),
                seen.copy(dir, &base.file.name),
            ) {
                let _none = kept.insert(app.clone(), SegmentsKept { oldest, segments });
            }
        }
        *lock(&self.clean_up.kept) = kept;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_counts_as_taken_an_hour_and_the_time_of_its_file_before_it_was_last_known() {
        let copy = |at, confirmed_at, state_bytes| CopyManifest {
            at,
            confirmed_at,
            state_bytes,
            ..copy::tests::manifest(&[])
        };
        let size = 100 * 1024 * 1024 * 1024;
        let after = |at, confirmed_at, bytes| taken_after(&copy(at, confirmed_at, bytes));
        assert_eq!(after(100_000, None, 0), 100_000 - 3_600 - 60);
        assert_eq!(after(100_000, None, size), 100_000 - 3_600 - 60 - 5_120);
        // The last entry of a quiet app is long before its copy.
        assert_eq!(after(5_000, Some(100_000), 0), 100_000 - 3_600 - 60);
        assert_eq!(after(100_000, Some(99_000), 0), 100_000 - 3_600 - 60);
        assert_eq!(after(10, None, 0), 0);
    }
}
