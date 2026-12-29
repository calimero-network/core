//! The bytes of apps' files in the backup directory
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use calimero_log::GroupId;
use tracing::{info, warn};

use super::segments::REPAIR_PER_PASS;
use super::{off_workers, Node};
use crate::backup::uploads::Uploads;
use crate::backup::{self, Checked, CheckedGroup, Found, SegmentHash, Span, Waiting, RELIST_AFTER};
use crate::types::{now_secs, AppRecord};

/// How long one backup pass copies the bytes of apps' files into `--backup-dir`.
pub const SEGMENT_COPY_PER_PASS: Duration = Duration::from_secs(20);
/// After each segment a pass rests this many times as long as copying it took.
const COPY_REST: u32 = 3;
/// How long after a backup its files' bytes are held for it in the node's store.
pub(crate) const BACKUP_HOLD_SECS: u64 = 7 * 86_400;
/// How long an app's directory without a backup is unchanged before its files' bytes go.
const ORPHANED_AFTER: Duration = Duration::from_secs(86_400);
/// How many backups a refused restore reads to name one that is complete.
const MAX_OFFERS: usize = 3;
/// With less than this share of a disk free, nothing is held on it, or copied to it, for a backup.
const LOW_DISK_PERCENT: u64 = 15;
/// Percent of the disk a full copy leaves free: below [`LOW_DISK_PERCENT`], as a new one lets older
/// files go.
const COPY_LEAVES_PERCENT: u64 = 5;

/// What waits, by app: a pass works on a copy, which costs little however many segments wait.
type AllWaiting = BTreeMap<String, Arc<Waiting>>;

/// What backups list and the directory lacks, and what became of it.
#[derive(Default)]
pub(crate) struct BackupFiles {
    /// By app; `None` until [`Node::know_waiting`] read what the last run of this node left.
    waiting: Mutex<Option<AllWaiting>>,
    /// The apps whose note of it does not read: any segment may be one that waits for them.
    unread: Mutex<BTreeSet<String>>,
    /// Whether the log says that the directory does not list.
    not_listed: AtomicBool,
    /// [`Uploads::looked_ahead`] as the last pass read it, 0 for `None`.
    looked_ahead: AtomicU64,
    /// Whether the log says that no segment counts as uploaded.
    not_uploaded: AtomicBool,
    /// Held for each change of what waits or of the segments in the directory, never while bytes are
    /// read or fetched: a state backup waits for one segment at most.
    noting: Mutex<()>,
    /// Held while a pass copies segments: one pass does at a time.
    copying: tokio::sync::Mutex<()>,
    /// The segments the last sweep left only for a backup.
    pub(super) held: AtomicU64,
    lost: AtomicU64,
    /// The app whose segment was copied or asked for last: the next pass begins after it.
    last_copied: Mutex<Option<String>>,
    /// When [`Node::drop_orphans`] looked last.
    orphans_looked: Mutex<Option<Instant>>,
}

impl BackupFiles {
    fn waiting(&self) -> MutexGuard<'_, Option<AllWaiting>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn noting(&self) -> MutexGuard<'_, ()> {
        self.noting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unread(&self) -> MutexGuard<'_, BTreeSet<String>> {
        (self.unread.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    fn last_copied(&self) -> MutexGuard<'_, Option<String>> {
        (self.last_copied.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// The segments that wait to be copied (`None` until every note of them was read), those held
    /// for it, and those given up since the start.
    pub(crate) fn counts(&self) -> (Option<u64>, u64, u64) {
        let waiting = self.waiting();
        let waits = waiting
            .iter()
            .flatten()
            .map(|(_, w)| w.segments.len())
            .sum::<usize>();
        let known = waiting.is_some() && self.unread().is_empty();
        (
            known.then_some(waits as u64),
            self.held.load(Ordering::Relaxed),
            self.lost.load(Ordering::Relaxed),
        )
    }

    /// Logs that no segment in the backup directory counts as uploaded, once until one may.
    fn tell_uploads(&self, uploads: Option<&Uploads>) {
        let Some(kind) = uploads.and_then(Uploads::no_segment) else {
            self.not_uploaded.store(false, Ordering::Relaxed);
            return;
        };
        if !self.not_uploaded.swap(true, Ordering::Relaxed) {
            warn!(
                kind,
                "the uploader's state counts no file bytes as uploaded; the node deletes none \
                 from the backup directory until it does"
            );
        }
    }

    /// Whether a backup waits to copy `hash`, for less than [`BACKUP_HOLD_SECS`].
    pub(super) fn waits_for(&self, hash: &str) -> bool {
        let Some(hash) = SegmentHash::parse(hash) else {
            return false;
        };
        let now = now_secs();
        (self.waiting().iter().flatten())
            .any(|(_, w)| w.segments.get(&hash).is_some_and(|s| is_held(*s, now)))
    }

    /// Every segment [`Self::waits_for`] answers for.
    fn all_held(&self) -> HashSet<SegmentHash> {
        let now = now_secs();
        (self.waiting().iter().flatten())
            .flat_map(|(_, w)| w.segments.iter())
            .filter(|(_, span)| is_held(**span, now))
            .map(|(hash, _)| *hash)
            .collect()
    }
}

fn is_held((first, _): Span, now: u64) -> bool {
    now.saturating_sub(first) < BACKUP_HOLD_SECS
}

/// Marks the backups as not complete that list a segment that is not in the `newest` one and that
/// `may_come` says no pass can copy any more. Answers how many segments those are.
fn mark_lost(
    waits: &mut Arc<Waiting>,
    newest: &HashSet<&SegmentHash>,
    may_come: impl Fn(&SegmentHash, Span) -> bool,
) -> usize {
    let lost: Vec<_> = (waits.segments.iter())
        .filter(|(hash, span)| !newest.contains(hash) && !may_come(hash, **span))
        .map(|(hash, span)| (*hash, *span))
        .collect();
    if !lost.is_empty() {
        let waits = Arc::make_mut(waits);
        for (hash, span) in &lost {
            let _span = waits.segments.remove(hash);
            let _new = waits.lost.insert(*span);
        }
    }
    lost.len()
}

/// Every `waiting` segment with its app: one of each app in turn, from the app after `last` on. An
/// app's own come in no order, so that a pass does not ask for the same few again that none gives.
fn in_turn(waiting: &AllWaiting, last: Option<&str>) -> Vec<(Arc<str>, SegmentHash)> {
    let mut queues: VecDeque<_> = (waiting.iter())
        .map(|(app, w)| {
            (
                Arc::from(app.as_str()),
                w.segments.keys().collect::<HashSet<_>>().into_iter(),
            )
        })
        .collect();
    let after = |app: &String| last.is_some_and(|l| app.as_str() > l);
    queues.rotate_left(waiting.keys().position(after).unwrap_or(0));
    let mut all = Vec::new();
    while let Some((app, mut hashes)) = queues.pop_front() {
        if let Some(hash) = hashes.next() {
            all.push((Arc::clone(&app), *hash));
            queues.push_back((app, hashes));
        }
    }
    all
}

/// Whether the disk `at` is on has less than [`LOW_DISK_PERCENT`] free; `false` when it does not say.
pub(super) fn disk_is_low(at: &Path) -> bool {
    let low = |(free, all)| u128::from(free) * 100 < u128::from(all) * u128::from(LOW_DISK_PERCENT);
    space(at).is_some_and(low)
}

/// Whether `bytes` more leave [`COPY_LEAVES_PERCENT`] of the disk `at` is on free; `true` when it
/// does not say.
fn leaves_room(at: &Path, bytes: u64) -> bool {
    let fits = |(free, all): (u64, u64)| {
        let left = u128::from(free).checked_sub(u128::from(bytes));
        left.is_some_and(|left| left * 100 >= u128::from(all) * u128::from(COPY_LEAVES_PERCENT))
    };
    space(at).is_none_or(fits)
}

/// The free and all bytes of the disk `at` is on.
#[allow(clippy::useless_conversion, reason = "u32 on macOS")]
fn space(at: &Path) -> Option<(u64, u64)> {
    #[cfg(feature = "testing")]
    if let Some(free) = crate::testing::disk_free_of(at) {
        return free;
    }
    let found = disk_of(at)?;
    let bytes = |blocks: u64| blocks.checked_mul(u64::from(found.f_frsize));
    Some((
        bytes(u64::from(found.f_bavail))?,
        bytes(u64::from(found.f_blocks))?,
    ))
}

/// No full copy was begun: the disk has no room for it.
#[derive(Debug, thiserror::Error)]
#[error("a full copy would leave less than {COPY_LEAVES_PERCENT} % of the disk free")]
pub(super) struct NoRoom;

/// The bytes free on the disk `at` lies on.
pub(super) fn bytes_free(at: &Path) -> Option<u64> {
    space(at).map(|(free, _)| free)
}

/// The bytes that can be written to the disk `at` lies on before it is low ([`LOW_DISK_PERCENT`]).
#[allow(clippy::useless_conversion, reason = "u32 on macOS")]
pub(super) fn bytes_until_low(at: &Path) -> Option<u64> {
    let found = disk_of(at)?;
    let (free, all) = (u64::from(found.f_bavail), u64::from(found.f_blocks));
    // As for `disk_is_low`: a test does not depend on how full its machine is.
    let blocks = if cfg!(feature = "testing") {
        free
    } else {
        until_low(free, all)
    };
    blocks.checked_mul(u64::from(found.f_frsize))
}

const fn until_low(free: u64, all: u64) -> u64 {
    free.saturating_sub((all / 100).saturating_mul(LOW_DISK_PERCENT))
}

fn disk_of(at: &Path) -> Option<libc::statvfs> {
    use std::os::unix::ffi::OsStrExt as _;

    let path = std::ffi::CString::new(at.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain numbers, for which all zeroes is a value.
    let mut found: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` ends in NUL and `found` is a valid place for the answer, both for the call.
    let failed = unsafe { libc::statvfs(path.as_ptr(), &raw mut found) } != 0;
    (!failed).then_some(found)
}

impl Node {
    /// Refuses with [`NoRoom`] a full copy of `group`'s state into `dir` that may not fit: as large
    /// as the state, and once more where the node's own disk takes the sealed file it is made from.
    pub(super) fn room_for_copy(&self, dir: &Path, group: GroupId) -> eyre::Result<()> {
        use std::os::unix::fs::MetadataExt as _;

        let bytes = self.engine.state_bytes(group)?.unwrap_or_default();
        let disk = |at: &Path| std::fs::metadata(at).map(|m| m.dev()).ok();
        let own = &self.config.data_dir;
        let fits = if disk(own) == disk(dir) {
            leaves_room(dir, bytes.saturating_mul(2))
        } else {
            leaves_room(dir, bytes) && leaves_room(own, bytes)
        };
        eyre::ensure!(fits, NoRoom);
        Ok(())
    }

    /// Reads what the last run of this node left waiting, once: a deletion may come before the
    /// first backup pass.
    ///
    /// # Errors
    /// The directory does not list. The next call tries again; until then any segment may be one
    /// that waits.
    fn know_waiting(&self) -> std::io::Result<()> {
        let Some(dir) = &self.config.backup_dir else {
            return Ok(());
        };
        if self.backup_files.waiting().is_some() {
            return Ok(());
        }
        let read = off_workers(|| backup::all_waiting(dir, &self.cluster_key));
        let not_listed = &self.backup_files.not_listed;
        let (left, unread) = read.inspect_err(|e| {
            if !not_listed.swap(true, Ordering::Relaxed) {
                warn!(error_kind = ?e.kind(), "the backup directory does not list; the node deletes no file bytes until it does");
            }
        })?;
        not_listed.store(false, Ordering::Relaxed);
        let mut waiting = self.backup_files.waiting();
        if waiting.is_none() {
            *self.backup_files.unread() = unread;
            *waiting = Some(
                (left.into_iter())
                    .map(|(app, w)| (app, Arc::new(w)))
                    .collect(),
            );
        }
        Ok(())
    }

    /// Whether every note of what waits was read, so that a segment none names may go.
    pub(super) fn knows_all_waiting(&self) -> bool {
        self.know_waiting().is_ok() && self.backup_files.unread().is_empty()
    }

    /// Reads the notes again that did not read. Answers the apps whose still do not.
    fn read_unread(&self, dir: &Path) -> Vec<(String, eyre::Report)> {
        let mut failed = Vec::new();
        let unread = self.backup_files.unread().clone();
        for app in unread {
            match off_workers(|| backup::waiting_of(dir, &self.cluster_key, &app)) {
                Ok(noted) => {
                    if let Some(noted) = noted {
                        let mut waiting = self.backup_files.waiting();
                        let all = waiting.get_or_insert_default();
                        Arc::make_mut(all.entry(app.clone()).or_default()).add(noted);
                    }
                    let _was = self.backup_files.unread().remove(&app);
                }
                Err(e) => failed.push((app, e.into())),
            }
        }
        failed
    }

    /// Notes what waits for `app`, but never over a note that did not read.
    fn note_waiting(&self, dir: &Path, app: &str, waits: &Waiting) -> eyre::Result<()> {
        if self.backup_files.unread().contains(app) {
            return Ok(());
        }
        backup::note_waiting(dir, &self.cluster_key, app, waits)
    }

    /// [`SEGMENT_COPY_PER_PASS`], or what a test set.
    fn segment_copy_per_pass(&self) -> Duration {
        #[cfg(feature = "testing")]
        return Duration::from_millis(self.probes.segment_copy_ms.load(Ordering::Relaxed));
        #[cfg(not(feature = "testing"))]
        SEGMENT_COPY_PER_PASS
    }

    /// Has each backup pass copy file bytes for `limit` at most.
    #[cfg(feature = "testing")]
    pub fn limit_segment_copy(&self, limit: Duration) {
        let ms = limit.as_millis() as u64;
        self.probes.segment_copy_ms.store(ms, Ordering::Relaxed);
    }

    /// What the sweep must leave for a backup now (`None`: everything, as what waits is not
    /// known): nothing while the disk is low, so a backup directory that takes no more files does
    /// not fill it.
    pub(super) fn held_for_backups(&self) -> Option<HashSet<SegmentHash>> {
        let held = (self.knows_all_waiting()).then(|| self.backup_files.all_held());
        if held.as_ref().is_none_or(|h| !h.is_empty()) && disk_is_low(&self.config.data_dir) {
            warn!(
                segments = held.map(|h| h.len()),
                "the disk is low: file bytes that wait for a backup are not held back from deletion"
            );
            return Some(HashSet::new());
        }
        held
    }

    /// Holds those of the `listed` segments `dir` lacks for the backup of `app` about to be written,
    /// over a restart and the app's deletion too, until a pass has copied them. Those `dir` has are
    /// noted as listed again. `last` is what the pass before found of the app: what its backup
    /// lists is copied, or waits already.
    ///
    /// # Errors
    /// The note of those listed again is not written, or the directory does not list: then the
    /// backup must not be written either.
    pub(super) fn hold_for_backup(
        &self,
        dir: &Path,
        app: &str,
        listed: Vec<SegmentHash>,
        last: Option<&CheckedGroup>,
    ) -> eyre::Result<()> {
        let known: HashSet<&SegmentHash> = (last.and_then(CheckedGroup::segments_noted))
            .map_or_else(HashSet::new, |segments| segments.iter().collect());
        let mut new: Vec<&SegmentHash> = listed.iter().filter(|h| !known.contains(h)).collect();
        if new.is_empty() {
            return Ok(());
        }
        let _noting = self.backup_files.noting();
        let key = backup::file_key(&self.cluster_key, app);
        let named = |hash: &&SegmentHash| backup::segment_name(&key, &hash.to_string());
        backup::list_again(dir, app, new.iter().map(named))?;
        // Where they do not list, all wait, and the pass finds which are there.
        let kept = backup::kept_segments(dir, app).unwrap_or_default();
        new.retain(|hash| !kept.contains(&named(hash)));
        if new.is_empty() {
            return Ok(());
        }
        self.know_waiting()?;
        let now = now_secs();
        let waits = {
            let mut waiting = self.backup_files.waiting();
            let waits = (waiting.get_or_insert_default())
                .entry(app.to_owned())
                .or_default();
            let segments = &mut Arc::make_mut(waits).segments;
            for hash in new {
                let _span = segments.entry(*hash).or_insert((now, now));
            }
            Arc::clone(waits)
        };
        // The end of the pass writes it again, and says so if that fails too.
        if self.note_waiting(dir, app, &waits).is_err() {
            warn!(app = %app, "which file bytes wait for a backup was not written down yet");
        }
        Ok(())
    }

    /// What waits for the backups of `app` now, for [`Self::release_hold`].
    ///
    /// # Errors
    /// The directory does not list.
    pub(super) fn waits_of(&self, app: &str) -> std::io::Result<Option<Arc<Waiting>>> {
        self.know_waiting()?;
        Ok((self.backup_files.waiting().as_ref()).and_then(|all| all.get(app).cloned()))
    }

    /// Undoes [`Self::hold_for_backup`] for a backup of `app` that was not written: only what
    /// waited `before` it still does.
    pub(super) fn release_hold(&self, dir: &Path, app: &str, before: Option<Arc<Waiting>>) {
        let _noting = self.backup_files.noting();
        if self.waits_of(app).is_ok_and(|now| now == before) {
            return;
        }
        let waits = before.clone().unwrap_or_default();
        {
            let mut waiting = self.backup_files.waiting();
            let all = waiting.get_or_insert_default();
            let _held = match before {
                Some(before) => all.insert(app.to_owned(), before),
                None => all.remove(app),
            };
        }
        if self.note_waiting(dir, app, &waits).is_err() {
            warn!(app = %app, "file bytes noted as waiting for a backup that was not written stay noted");
        }
    }

    /// Notes which segments `dir` lacks of those the backups there list, drops what none lists, and
    /// tells what the state pass `checked`. Answers the apps it failed for.
    pub(super) fn note_backup_segments(
        &self,
        dir: &Path,
        mut checked: Checked,
    ) -> Vec<(String, eyre::Report)> {
        // Until it is told: copying that ends meanwhile would be told as still to do.
        let _noting = self.backup_files.noting();
        let failed = self.note_listed(dir, &mut checked);
        checked.at = now_secs();
        self.tell_checked(checked);
        failed
    }

    fn note_listed(&self, dir: &Path, checked: &mut Checked) -> Vec<(String, eyre::Report)> {
        if let Err(e) = self.know_waiting() {
            (checked.groups.values_mut()).for_each(CheckedGroup::read_again);
            return vec![(backup::SEGMENTS.to_owned(), e.into())];
        }
        let mut failed = self.read_unread(dir);
        for (app, _) in &failed {
            if let Some(group) = checked.groups.get_mut(app) {
                group.has_an_unread_note();
            }
        }
        // Read once a pass: its times and what it names may go back.
        let uploads = (self.config.backup_upload_state.as_deref()).map(Uploads::read);
        self.backup_files.tell_uploads(uploads.as_ref());
        let ahead = uploads.as_ref().and_then(Uploads::looked_ahead);
        (self.backup_files.looked_ahead).store(ahead.unwrap_or(0), Ordering::Relaxed);
        failed.extend(self.drop_orphans(dir, checked, uploads.as_ref()));
        let mut waiting = self.backup_files.waiting().clone().unwrap_or_default();
        let before: BTreeSet<String> = waiting.keys().cloned().collect();
        // The others are as the last pass left them: nothing to list, on a node of many idle apps.
        let to_do = |app: &String, group: &CheckedGroup| group.relisted || before.contains(app);
        for (app, group) in checked.groups.iter().filter(|(a, g)| to_do(a, g)) {
            if let Some((segments, written_at)) = group.segments() {
                let waits = waiting.entry(app.clone()).or_default();
                let noted = |h| (waits.segments.get(h)).is_some_and(|span| span.1 == written_at);
                if !segments.iter().all(noted) {
                    let waits = Arc::make_mut(waits);
                    for hash in &**segments {
                        let span = waits.segments.entry(*hash);
                        span.or_insert((written_at, written_at)).1 = written_at;
                    }
                }
            }
        }
        let _not_listed = self.drop_kept(dir, &mut waiting, &mut failed);
        for (app, waits) in &mut waiting {
            if let Some(oldest) = checked.groups.get(app).and_then(|g| g.oldest()) {
                if waits.lost.iter().any(|(_, last)| *last < oldest) {
                    Arc::make_mut(waits)
                        .lost
                        .retain(|(_, last)| *last >= oldest);
                }
            }
        }
        waiting.retain(|_, waits| !waits.is_empty());
        for (app, group) in checked.groups.iter_mut().filter(|(a, g)| to_do(a, g)) {
            group.lacks_files(waiting.get(app).map(|w| &**w));
            let key = backup::file_key(&self.cluster_key, app);
            if let Err(e) = group.prune_segments(dir, app, &key, uploads.as_ref()) {
                failed.push((app.clone(), e));
            }
        }
        self.write_notes(dir, &before, &waiting, &mut failed);
        *self.backup_files.waiting() = Some(waiting);
        failed
    }

    /// Copies the segments that wait for a backup, for at most [`SEGMENT_COPY_PER_PASS`]; states are
    /// backed up meanwhile. Answers the apps it failed for.
    pub(super) async fn copy_backup_segments(&self) -> Vec<(String, eyre::Report)> {
        let Some(dir) = &self.config.backup_dir else {
            return Vec::new();
        };
        let _one = self.backup_files.copying.lock().await;
        let until = tokio::time::Instant::now() + self.segment_copy_per_pass();
        let last = self.backup_files.last_copied().clone();
        let waiting = match &*self.backup_files.waiting() {
            Some(all) if !all.is_empty() => in_turn(all, last.as_deref()),
            _ => return Vec::new(),
        };
        let failed = self.copy_waiting(dir, waiting, until).await;
        let mut failed: Vec<_> = failed.into_iter().collect();
        off_workers(|| self.note_copied(dir, &mut failed));
        failed
    }

    /// Notes and tells what still waits after copying, and what cannot be copied any more.
    fn note_copied(&self, dir: &Path, failed: &mut Vec<(String, eyre::Report)>) {
        let _noting = self.backup_files.noting();
        let mut waiting = self.backup_files.waiting().clone().unwrap_or_default();
        let before = waiting.keys().cloned().collect();
        // Of these it is not known which segments are there already: none counts as lost.
        let not_listed = self.drop_kept(dir, &mut waiting, failed);
        if let Some(checked) = self.backups_checked() {
            let mut checked = Arc::unwrap_or_clone(checked);
            self.mark_lost(&checked, &mut waiting, &not_listed);
            for (app, group) in &mut checked.groups {
                group.lacks_files(waiting.get(app).map(|w| &**w));
            }
            self.tell_checked(checked);
        }
        self.write_notes(dir, &before, &waiting, failed);
        *self.backup_files.waiting() = Some(waiting);
    }

    /// Takes the segments `dir` has off `waiting`. Answers the apps whose segments do not list.
    fn drop_kept(
        &self,
        dir: &Path,
        waiting: &mut AllWaiting,
        failed: &mut Vec<(String, eyre::Report)>,
    ) -> HashSet<String> {
        let mut not_listed = HashSet::new();
        for (app, waits) in waiting {
            let key = backup::file_key(&self.cluster_key, app);
            match backup::kept_segments(dir, app) {
                Ok(kept) => {
                    let name = |hash: &SegmentHash| backup::segment_name(&key, &hash.to_string());
                    let here: Vec<_> = (waits.segments.keys().copied())
                        .filter(|hash| kept.contains(&name(hash)))
                        .collect();
                    if !here.is_empty() {
                        let segments = &mut Arc::make_mut(waits).segments;
                        for hash in &here {
                            let _span = segments.remove(hash);
                        }
                    }
                }
                Err(e) => {
                    failed.push((app.clone(), e.into()));
                    let _new = not_listed.insert(app.clone());
                }
            }
        }
        not_listed
    }

    /// Writes down what of `waiting` the notes of its apps, and of those `before`, do not say yet.
    fn write_notes(
        &self,
        dir: &Path,
        before: &BTreeSet<String>,
        waiting: &AllWaiting,
        failed: &mut Vec<(String, eyre::Report)>,
    ) {
        let none = Arc::default();
        for app in before.iter().chain(waiting.keys()).collect::<HashSet<_>>() {
            let now = waiting.get(app).unwrap_or(&none);
            // As it is on disk: the last pass may have failed to write it.
            let noted = backup::waiting_of(dir, &self.cluster_key, app);
            if noted.is_ok_and(|noted| noted.unwrap_or_default() == **now) {
                continue;
            }
            if let Err(e) = self.note_waiting(dir, app, now) {
                failed.push((app.clone(), e));
            }
        }
    }

    /// The backup of `app_id` to restore instead of `refused`, whose segments `missing` are not to
    /// be had, whatever has their name: the next complete one after it, else the last before it.
    /// `None`: none of the [`MAX_OFFERS`] tried is complete.
    pub(super) fn complete_instead(
        &self,
        app_id: &str,
        refused: &Found,
        missing: &HashSet<SegmentHash>,
    ) -> Option<String> {
        let app_dir = refused.path.parent()?;
        let dir = app_dir.parent()?;
        let key = backup::file_key(&self.cluster_key, app_id);
        off_workers(|| {
            let kept = backup::kept_segments(dir, app_id).unwrap_or_default();
            let here = |segment: &SegmentHash| {
                let hash = segment.to_string();
                !missing.contains(segment)
                    && (kept.contains(&backup::segment_name(&key, &hash))
                        || self.engine.has_segment(&hash).unwrap_or(false))
            };
            let complete = |name: &String| {
                backup::find(dir, &self.cluster_key, app_id, name)
                    .map_err(eyre::Report::msg)
                    .and_then(|f| {
                        let (group, id) = (f.group, &f.snapshot_id);
                        backup::listed_segments(&self.cluster_key, group, id, &f.path, true)
                    })
                    .is_ok_and(|(segments, _)| segments.iter().all(here))
            };
            backup::instead_of(dir, &self.cluster_key, app_id, refused)
                .into_iter()
                .take(MAX_OFFERS)
                .find(complete)
        })
    }

    /// Copy `waiting` segments into `dir`, taking each that is there off what waits: first those this
    /// node holds, then, with the time left, some it fetches from the other replicas of their app.
    /// None while the directory's disk is low: the backups of the states need the room.
    async fn copy_waiting(
        &self,
        dir: &Path,
        waiting: Vec<(Arc<str>, SegmentHash)>,
        until: tokio::time::Instant,
    ) -> BTreeMap<String, eyre::Report> {
        let mut failed = BTreeMap::new();
        let mut absent = Vec::new();
        let ends = || {
            let low = disk_is_low(dir);
            if low {
                warn!("the backup directory's disk is low: the bytes of apps' files are not copied into it");
            }
            low || tokio::time::Instant::now() >= until
        };
        for (app, segment) in waiting {
            if ends() {
                return failed;
            }
            if failed.contains_key(&*app) {
                continue;
            }
            if !(self.copy_local(dir, &app, segment, until, &mut failed)).await {
                absent.push((app, segment));
            }
        }
        let mut silent = HashSet::new();
        let mut asked = 0;
        for (app, segment) in absent {
            let record = self.sys(|s| s.apps.records.get(&*app).cloned());
            let peers = record.map_or_else(Vec::new, |r| self.other_replicas(&r));
            if peers.is_empty() || failed.contains_key(&*app) {
                continue;
            }
            if asked == REPAIR_PER_PASS || ends() {
                break;
            }
            asked += 1;
            *self.backup_files.last_copied() = Some((*app).to_owned());
            let hash = segment.to_string();
            let fetch = self.fetch_in_turn(&hash, &peers, &mut silent);
            let _fetched = tokio::time::timeout_at(until, fetch).await;
            let _copied = (self.copy_local(dir, &app, segment, until, &mut failed)).await;
        }
        failed
    }

    /// Copies `segment` where this node holds it, then rests as [`COPY_REST`] says, up to `until`:
    /// the node's other work shares its processors and disks. Answers whether it held it.
    async fn copy_local(
        &self,
        dir: &Path,
        app: &str,
        segment: SegmentHash,
        until: tokio::time::Instant,
        failed: &mut BTreeMap<String, eyre::Report>,
    ) -> bool {
        let began = Instant::now();
        let Some(bytes) = self.local_segment(&segment.to_string()) else {
            return false;
        };
        self.copy_segment(dir, app, segment, &bytes, failed);
        drop(bytes);
        let rest = tokio::time::sleep(began.elapsed() * COPY_REST);
        let _until = tokio::time::timeout_at(until, rest).await;
        true
    }

    fn copy_segment(
        &self,
        dir: &Path,
        app: &str,
        segment: SegmentHash,
        bytes: &[u8],
        failed: &mut BTreeMap<String, eyre::Report>,
    ) {
        *self.backup_files.last_copied() = Some(app.to_owned());
        let key = backup::file_key(&self.cluster_key, app);
        let copied = off_workers(|| {
            let _noting = self.backup_files.noting();
            let hash = segment.to_string();
            // So that it is uploaded only once the uploader looked again, also after a restart.
            let ahead = self.backup_files.looked_ahead.load(Ordering::Relaxed);
            let at = (ahead > 0).then(|| Duration::from_secs(ahead));
            let at = at.and_then(|at| UNIX_EPOCH.checked_add(at));
            backup::keep_segment(dir, app, &key, &hash, bytes, at)?;
            if let Some(waits) = (self.backup_files.waiting().as_mut()).and_then(|w| w.get_mut(app))
            {
                let _since = Arc::make_mut(waits).segments.remove(&segment);
            }
            Ok(())
        });
        if let Err(e) = copied {
            warn!(app = %app, "the bytes of an app's files were not backed up; the backup goes on");
            let _none = failed.insert(app.to_owned(), e);
        }
    }

    /// Begins the clean-up of `dir`, in which nothing is deleted while a note of what waits does not
    /// read: says so to the groups `covered` ([`CheckedGroup::may_prune`]), and deletes their backups
    /// that are uploaded and no longer needed ([`Self::drop_uploaded`]) and the segments left of apps
    /// with no backup there, which no pass covers. Looks for those once in
    /// [`RELIST_AFTER`]. Answers the apps it failed for.
    fn drop_orphans(
        &self,
        dir: &Path,
        covered: &mut Checked,
        uploads: Option<&Uploads>,
    ) -> Vec<(String, eyre::Report)> {
        let may_delete = self.knows_all_waiting();
        for group in covered.groups.values_mut() {
            group.may_prune = may_delete;
        }
        if !may_delete {
            return Vec::new();
        }
        let mut failed = uploads.map_or_else(Vec::new, |u| self.drop_uploaded(dir, covered, u));
        let age = self.orphan_age();
        let mut looked = (self.backup_files.orphans_looked)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if looked.is_some_and(|at| at.elapsed() < age.min(RELIST_AFTER)) {
            return failed;
        }
        *looked = Some(Instant::now());
        let apps = match backup::app_names(dir) {
            Ok(apps) => apps,
            Err(e) => {
                failed.push((backup::SEGMENTS.to_owned(), e.into()));
                return failed;
            }
        };
        for app in (apps.into_iter()).filter(|n| !covered.groups.contains_key(n)) {
            match backup::drop_orphans(dir, &app, age, uploads) {
                Ok(true) => {
                    let _waits =
                        (self.backup_files.waiting().as_mut()).and_then(|w| w.remove(&app));
                }
                Ok(false) => {}
                Err(e) => failed.push((app, e)),
            }
        }
        failed
    }

    /// Delete the backups in `dir` of the groups `covered` that are uploaded and no longer needed
    /// ([`CheckedGroup::drop_uploaded`]), but none of an app being restored or moved: its restore
    /// may read one, also before the app's record names it. Answers the groups it failed for.
    fn drop_uploaded(
        &self,
        dir: &Path,
        covered: &mut Checked,
        uploads: &Uploads,
    ) -> Vec<(String, eyre::Report)> {
        let mut failed = Vec::new();
        let me = self.this.lock().ok().and_then(|w| w.upgrade());
        for (subject, group) in &mut covered.groups {
            let claim = || {
                let claim = me.as_ref()?.begin_move(subject)?;
                let restores = |a: &AppRecord| a.restore.is_some();
                let restored = self.sys(|s| s.apps.records.get(subject).is_some_and(restores));
                (!restored).then_some(claim)
            };
            match group.drop_uploaded(dir, subject, &self.cluster_key, uploads, claim) {
                Ok(0) => {}
                Ok(backups) => info!(
                    subject = %subject,
                    backups,
                    "deleted uploaded backups older than the newest complete one"
                ),
                Err(e) => failed.push((subject.clone(), e)),
            }
        }
        failed
    }

    /// [`ORPHANED_AFTER`], or what a test set.
    fn orphan_age(&self) -> Duration {
        #[cfg(feature = "testing")]
        if let Some(age) = crate::testing::ORPHANED_AFTER.get(&self.config.data_dir) {
            return age;
        }
        ORPHANED_AFTER
    }

    /// [`mark_lost`] in every app, counted and logged. A segment not here is lost once the app no
    /// longer lists it, as no replica then serves it, or once it is past the time to hold.
    fn mark_lost(&self, checked: &Checked, waiting: &mut AllWaiting, not_listed: &HashSet<String>) {
        let now = now_secs();
        for (app, waits) in waiting.iter_mut().filter(|(a, _)| !not_listed.contains(*a)) {
            let newest: HashSet<&SegmentHash> = (checked.groups.get(app))
                .and_then(|g| g.segments())
                .map_or_else(HashSet::new, |(segments, _)| segments.iter().collect());
            let hosted = self.hosted(app).is_some();
            let lost = mark_lost(waits, &newest, |segment, span| {
                let hash = segment.to_string();
                off_workers(|| self.engine.has_segment(&hash).unwrap_or(true))
                    || if hosted {
                        self.holds_segment(&hash)
                    } else {
                        is_held(span, now)
                    }
            });
            if lost > 0 {
                warn!(app = %app, segments = lost, "bytes of deleted files are gone before the backups that list them had them: those are marked as not complete");
                let _before = self
                    .backup_files
                    .lost
                    .fetch_add(lost as u64, Ordering::Relaxed);
            }
        }
        waiting.retain(|_, waits| !waits.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_may_be_written_leaves_the_disk_its_part() {
        assert_eq!(until_low(400, 1000), 250);
        assert_eq!([until_low(150, 1000), until_low(10, 1000)], [0, 0]);
    }
    use crate::backup::tests::hash_of;
    use crate::log_safe::tests::logged;

    #[test]
    fn what_waits_is_not_counted_before_the_notes_were_read() {
        let files = BackupFiles::default();
        assert_eq!(files.counts(), (None, 0, 0));
        *files.waiting() = Some(BTreeMap::new());
        assert_eq!(files.counts(), (Some(0), 0, 0));
    }

    #[test]
    fn that_nothing_counts_as_uploaded_is_logged_once_until_something_does() {
        let files = BackupFiles::default();
        let log = |uploads: Option<Uploads>| logged(|| files.tell_uploads(uploads.as_ref())).1;
        let nothing = || Some(Uploads::of(Err("tooOld")));
        assert_eq!(log(None), "");
        assert!(log(nothing()).contains("tooOld"));
        assert_eq!(log(nothing()), "");
        assert_eq!(log(Some(Uploads::of(Ok(1)))), "");
        assert!(log(nothing()).contains("tooOld"));
    }

    #[test]
    fn a_segment_is_held_for_seven_days_after_its_backup() {
        assert!(is_held((1_000, 2_000), 1_000));
        assert!(is_held((1_000, 2_000), 1_000 + BACKUP_HOLD_SECS - 1));
        assert!(!is_held((1_000, 2_000), 1_000 + BACKUP_HOLD_SECS));
    }

    #[test]
    fn a_lost_segment_marks_the_backups_that_list_it() {
        let segments = ["listed", "coming", "gone"].map(|h| (hash_of(h), (10, 20)));
        let mut waits = Arc::new(Waiting {
            segments: segments.into(),
            ..Waiting::default()
        });
        let listed = hash_of("listed");
        let coming = |h: &SegmentHash, _| *h == hash_of("coming");
        let lost = mark_lost(&mut waits, &[&listed].into(), coming);
        assert_eq!(lost, 1);
        assert_eq!(waits.lost, [(10, 20)].into());
        assert_eq!(
            waits.segments.keys().copied().collect::<HashSet<_>>(),
            [hash_of("coming"), listed].into()
        );
    }

    #[test]
    fn every_app_gives_one_segment_in_turn_from_the_one_after_the_last() {
        let waits = |hashes: &[&str]| Waiting {
            segments: (hashes.iter().map(|h| (hash_of(h), (1, 1)))).collect(),
            ..Waiting::default()
        };
        let waiting = [("a", ["1", "2"].as_slice()), ("b", &["3"]), ("c", &["4"])]
            .map(|(app, hashes)| (app.to_owned(), Arc::new(waits(hashes))));
        let apps = |last: Option<&str>| -> String {
            (in_turn(&waiting.clone().into(), last).into_iter())
                .map(|(app, _)| app.to_string())
                .collect()
        };
        assert_eq!(apps(None), "abca");
        assert_eq!(apps(Some("a")), "bcaa");
        assert_eq!(apps(Some("bb")), "caba", "an app that waits no more");
        assert_eq!(apps(Some("c")), "abca");
    }

    /// A disk of 100 GiB.
    #[cfg(feature = "testing")]
    #[test]
    fn a_copy_leaves_five_percent_of_the_disk_and_packs_stop_at_fifteen() {
        let dir = tempfile::tempdir().unwrap();
        let free = |percent| crate::testing::disk_free(dir.path(), percent);
        let gib = |n: u64| n << 30;
        free(14);
        assert!(disk_is_low(dir.path()));
        assert!(leaves_room(dir.path(), gib(9)) && !leaves_room(dir.path(), gib(9) + 1));
        free(15);
        assert!(!disk_is_low(dir.path()));
        free(4);
        assert!(!leaves_room(dir.path(), 0));
        free(100);
        assert!(!leaves_room(dir.path(), gib(101)), "more than there is");
    }

    #[test]
    fn a_disk_says_how_much_of_it_is_free() {
        let dir = tempfile::tempdir().unwrap();
        assert!(bytes_until_low(dir.path()).is_some());
        assert_eq!(bytes_until_low(&dir.path().join("none")), None);
    }
}
