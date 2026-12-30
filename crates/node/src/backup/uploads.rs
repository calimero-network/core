//! What the uploader, a program that copies a backup directory elsewhere, says it has: its state
//! file, which `--backup-upload-state` names
//! ([operator](https://calimero-network.github.io/core/protocol/operator/#backups)).

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use serde::Deserialize;

use super::{
    backup_names, file_key, kept_segments, manifest_path, opens_whole, parse_name, read_at_most,
    read_manifest, segment_name, stamp, sync_dir, CheckedGroup, Manifest, Opened, MANIFEST_SUFFIX,
};
use crate::node::restore::holds_app;

/// The format of the state file this release reads.
const STATE_FORMAT: u32 = 1;
/// A larger state file is not read: it names each file of the directory that is no segment.
const MAX_STATE_BYTES: u64 = 64 * 1024 * 1024;
const DAY_SECS: u64 = 86_400;
/// How old the uploader's last look at the segments may be before none is deleted on its word.
const STATE_MAX_AGE_SECS: u64 = 7 * DAY_SECS;
/// How long an uploaded file counts as such: the uploader sends it again after as long.
const DONE_MAX_AGE_SECS: u64 = 9 * DAY_SECS;
/// How long the bucket keeps a file, and how long it has to after the node deleted its own.
const BUCKET_KEEPS_SECS: u64 = 45 * DAY_SECS;
const RESTORABLE_SECS: u64 = 35 * DAY_SECS;
// A day to spare, for an upload that comes late and clocks that differ.
const _: () = assert!(DONE_MAX_AGE_SECS + DAY_SECS + RESTORABLE_SECS <= BUCKET_KEEPS_SECS);
/// How many backups are looked at for the newest complete one; past them none is deleted.
const MAX_COMPLETE_TRIED: usize = 3;

/// Of the state file, what a clean-up reads; every other field is passed over.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateFile {
    format: u32,
    /// Where it asks for its upload links.
    url: Option<String>,
    /// Unix seconds.
    answered_at: Option<u64>,
    parts: Option<Parts>,
    #[serde(default)]
    done: HashMap<String, Done>,
}

/// A file as it was uploaded: its size, its modification time in nanoseconds, and when.
#[derive(Debug, Deserialize)]
struct Done(u64, i64, u64);

/// Unix seconds, both.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Parts {
    kept_before: u64,
    at: u64,
}

/// Of the state file, whether the uploader gets its files away.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answered {
    format: u32,
    /// Where it asks for its upload links: no bucket's address.
    url: String,
    /// When the bucket last answered, Unix seconds.
    answered_at: Option<u64>,
}

/// How long ago the bucket may have answered last for uploads not to count as failing: then no full
/// copy is begun, and nothing is deleted, as without an answer the uploader cannot know that the files
/// now go to another one. It notes one every 10 minutes, and after each large file.
pub(crate) const UPLOADS_FAIL_AFTER_SECS: u64 = 60 * 60;

/// What the state file says of the uploader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Uploader {
    /// Its bucket answered at most [`UPLOADS_FAIL_AFTER_SECS`] ago.
    Works,
    /// Longer ago, and at most [`STATE_MAX_AGE_SECS`].
    Late,
    /// It did not, or the file does not read.
    Silent,
    /// The file names another address than this node is set to.
    OtherUrl,
}

/// What the state file at `path` says at `now` of the uploader that asks `url` for its links. Never
/// by the file's age: it is also written while nothing answers.
pub(crate) fn uploader(path: &Path, url: &str, now: u64) -> Uploader {
    let bytes = read_at_most(path, MAX_STATE_BYTES).ok().flatten();
    let state = bytes.and_then(|b| serde_json::from_slice::<Answered>(&b).ok());
    let Some(state) = state.filter(|s| s.format == STATE_FORMAT) else {
        return Uploader::Silent;
    };
    if state.url != url {
        return Uploader::OtherUrl;
    }
    let ago = state.answered_at.and_then(|at| now.checked_sub(at));
    match ago {
        Some(ago) if ago <= UPLOADS_FAIL_AFTER_SECS => Uploader::Works,
        Some(ago) if ago <= STATE_MAX_AGE_SECS => Uploader::Late,
        _ => Uploader::Silent,
    }
}

/// Which files of a backup directory are uploaded.
#[derive(Debug)]
pub(crate) struct Uploads {
    /// Every segment last written before this is, Unix seconds; `Err`: none is, and why.
    segments: Result<u64, &'static str>,
    /// The other files, by path in the directory.
    done: HashMap<String, Done>,
    /// Whether the bucket answered lately: else nothing is deleted on what `done` says.
    answered: bool,
    /// When this was read, Unix seconds.
    now: u64,
    /// When the uploader looked last, if that is after `now`: a clock went back.
    ahead: Option<u64>,
}

impl Uploads {
    /// As the state file at `path` says now, for a node told that the uploader asks `url` for its
    /// links.
    pub(crate) fn read(path: &Path, url: Option<&str>) -> Self {
        Self::read_at(
            path,
            url,
            crate::types::now_secs(),
            crate::metrics::started(),
        )
    }

    /// [`Self::read`] at `now`, in a process `started` then.
    fn read_at(path: &Path, url: Option<&str>, now: u64, started: u64) -> Self {
        let nothing = |kind| Self {
            segments: Err(kind),
            done: HashMap::new(),
            answered: false,
            now,
            ahead: None,
        };
        let bytes = read_at_most(path, MAX_STATE_BYTES).ok().flatten();
        let state = bytes.and_then(|b| serde_json::from_slice::<StateFile>(&b).ok());
        let Some(state) = state.filter(|s| s.format == STATE_FORMAT) else {
            return nothing("unreadable");
        };
        if url.is_some_and(|url| state.url.as_deref() != Some(url)) {
            return nothing("otherUrl");
        }
        let Some(Parts { kept_before, at }) = state.parts else {
            return nothing("noParts");
        };
        if kept_before == 0 || at == 0 {
            return nothing("nothingYet");
        }
        // It cannot know of what was written after it looked.
        let kept_before = kept_before.min(at);
        let segments = match now.checked_sub(at) {
            None => Err("inTheFuture"),
            Some(age) if age > STATE_MAX_AGE_SECS => Err("tooOld"),
            Some(_) if at > started => Ok(kept_before),
            // What this process wrote stays until the uploader has looked since it started.
            Some(_) => Ok(kept_before.min(started)),
        };
        let ago = state.answered_at.and_then(|last| now.checked_sub(last));
        let answered = ago.is_some_and(|ago| ago <= UPLOADS_FAIL_AFTER_SECS);
        Self {
            segments: segments.and_then(|s| answered.then_some(s).ok_or("noAnswer")),
            done: state.done,
            answered,
            now,
            ahead: (at > now).then_some(at),
        }
    }

    #[cfg(test)]
    pub(crate) fn of(segments: Result<u64, &'static str>) -> Self {
        Self {
            segments,
            done: HashMap::new(),
            answered: true,
            now: u64::MAX, // no file is dated later
            ahead: None,
        }
    }

    /// Why no segment counts as uploaded, `None` where one may.
    pub(crate) fn no_segment(&self) -> Option<&'static str> {
        self.segments.err()
    }

    /// When the uploader looked last, if by this node's clock that is yet to come: what the node
    /// writes now would count as written, and uploaded, before.
    pub(crate) fn looked_ahead(&self) -> Option<u64> {
        self.ahead
    }

    /// Whether the segment at `path` is uploaded. One dated later than now is dated now: the time
    /// it was given was wrong, and it would stay until then.
    ///
    /// # Errors
    /// The file does not say when it was last written, or does not take another time.
    pub(crate) fn has_segment(&self, path: &Path) -> std::io::Result<bool> {
        let Ok(before) = self.segments else {
            return Ok(false);
        };
        let m = std::fs::metadata(path)?;
        if u64::try_from(m.mtime()).is_ok_and(|written| written > self.now) {
            #[expect(clippy::disallowed_methods, reason = "only its time is set")]
            let file = std::fs::File::options().write(true).open(path)?;
            file.set_modified(UNIX_EPOCH + Duration::from_secs(self.now))?;
            return Ok(false);
        }
        Ok(u64::try_from(m.ctime().max(m.mtime())).is_ok_and(|written| written < before))
    }

    /// Whether the file `path` of `dir`, no segment, is uploaded as it is there now. One brought
    /// back since is not, whatever its modification time: it is there for a restore.
    ///
    /// # Errors
    /// It is not there, or does not say its size and time.
    fn has_file(&self, dir: &Path, path: &str) -> std::io::Result<bool> {
        let age = (self.uploaded_at(dir, path)?).and_then(|at| self.now.checked_sub(at));
        Ok(self.answered && age.is_some_and(|age| age <= DONE_MAX_AGE_SECS))
    }

    /// Whether the uploader says it uploaded a file of that path.
    pub(crate) fn names(&self, path: &str) -> bool {
        self.done.contains_key(path)
    }

    /// When the file `path` of `dir` was uploaded as it is there now, however long ago and whether
    /// or not the bucket still answers, Unix seconds.
    ///
    /// # Errors
    /// It is not there, or does not say its size and time.
    pub(crate) fn uploaded_at(&self, dir: &Path, path: &str) -> std::io::Result<Option<u64>> {
        let m = std::fs::metadata(dir.join(path))?;
        let mtime_ns = (m.mtime().checked_mul(1_000_000_000))
            .and_then(|secs| secs.checked_add(m.mtime_nsec()));
        let as_it_is = |Done(size, written, at): &&Done| {
            *size == m.len()
                && Some(*written) == mtime_ns
                && u64::try_from(m.ctime()).is_ok_and(|came| came <= *at)
        };
        Ok(self.done.get(path).filter(as_it_is).map(|Done(.., at)| *at))
    }

    /// Whether any file but segments may count as uploaded.
    pub(crate) fn has_any(&self) -> bool {
        self.answered && !self.done.is_empty()
    }

    /// Whether those of `parts` that are in `dir` are all uploaded, and the latest `ctime` of them.
    /// One may be gone: a clean-up cut short leaves the others.
    pub(crate) fn has_parts(&self, dir: &Path, parts: &[String]) -> std::io::Result<(bool, u64)> {
        let (mut uploaded, mut came) = (true, 0);
        for part in parts {
            let m = match std::fs::metadata(dir.join(part)) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                m => m?,
            };
            uploaded &= self.has_file(dir, part)?;
            came = came.max(u64::try_from(m.ctime()).unwrap_or_default());
        }
        Ok((uploaded, came))
    }

    /// Whether the backup `name` of `subject` is uploaded with its manifest. The manifest alone
    /// counts where the snapshot is gone: a clean-up cut short leaves it.
    fn has_backup(&self, dir: &Path, subject: &str, name: &str) -> std::io::Result<bool> {
        let has = |path: String, gone| match self.has_file(dir, &path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(gone),
            has => has,
        };
        Ok(has(format!("{subject}/{name}"), true)?
            && has(format!("{subject}/{name}{MANIFEST_SUFFIX}"), false)?)
    }
}

impl CheckedGroup {
    /// Delete the backups of `subject` in `dir` that are uploaded and written before the newest
    /// complete one: the newest whose segments are all there and that, of an app, holds its state.
    /// None while it is not clear which is the newest, or one looked at does not read, nor where
    /// `claim`, asked just before and held until they are gone, is refused. Answers how many went.
    ///
    /// # Errors
    /// The directory does not list, or a file does not go.
    pub(crate) fn drop_uploaded<C>(
        &mut self,
        dir: &Path,
        subject: &str,
        cluster_key: &[u8; 32],
        uploads: &Uploads,
        claim: impl FnOnce() -> Option<C>,
    ) -> eyre::Result<usize> {
        let (Some(opened), Some((oldest, _))) = (&self.opened, self.written) else {
            return Ok(0);
        };
        if Some(oldest) >= self.found.written_at || !self.still_opens() {
            return Ok(0);
        }
        let app_dir = dir.join(subject);
        let is_newest = |name: &str| {
            (opened.files[0].as_ref()).is_some_and(|(path, ..)| *path == app_dir.join(name))
        };
        let mut names = backup_names(&app_dir)?;
        names.retain(|name| parse_name(name).is_some());
        let mut uploaded = HashSet::new();
        for name in &names {
            if uploads.has_backup(dir, subject, name)? {
                let _new = uploaded.insert(name.clone());
            }
        }
        if uploaded.iter().all(|name| is_newest(name)) {
            return Ok(0);
        }

        let mut all: Vec<(Manifest, String)> = Vec::new();
        for name in names {
            let Ok(Some(manifest)) = read_manifest(&app_dir, cluster_key, subject, &name) else {
                return Ok(0);
            };
            all.push((manifest, name));
        }
        all.sort_by_key(|(m, _)| Reverse((m.written_at, m.index)));
        let Some((newest, _)) = all.iter().find(|(_, name)| is_newest(name)) else {
            return Ok(0);
        };
        let key = file_key(cluster_key, subject);
        let kept = kept_segments(dir, subject)?;
        let tried = (all.iter()).filter(|(m, name)| is_newest(name) || is_before(m, newest));
        let mut read = Vec::new();
        for (manifest, name) in tried.take(MAX_COMPLETE_TRIED) {
            let go: Vec<&String> = (all.iter())
                .filter(|(m, name)| is_before(m, manifest) && uploaded.contains(name))
                .map(|(_, name)| name)
                .collect();
            if go.is_empty() {
                break;
            }
            let segments = if is_newest(name) {
                opened.segments.clone()
            } else {
                let files = [
                    stamp(app_dir.join(name)),
                    stamp(manifest_path(&app_dir, name)),
                ];
                let before = self.read_before.iter().find(|o| o.files == files);
                let segments = match before {
                    Some(before) => before.segments.clone(),
                    None => match opens_whole(&app_dir, cluster_key, subject, name, true) {
                        Ok(Some(segments)) => segments,
                        _ => break,
                    },
                };
                read.push(Opened {
                    files,
                    segments: segments.clone(),
                });
                segments
            };
            let is_kept = |hash: String| kept.contains(&segment_name(&key, &hash));
            if segments.iter().all(|h| is_kept(h.to_string())) {
                let path = app_dir.join(name);
                if self.app
                    && !holds_app(cluster_key, manifest.group, &manifest.snapshot_id, &path)?
                {
                    continue;
                }
                let Some(_claim) = claim() else {
                    break;
                };
                // The manifests last: one alone still says when its backup was written.
                go.iter().try_for_each(|n| remove(&app_dir.join(n)))?;
                sync_dir(&app_dir)?;
                (go.iter()).try_for_each(|n| remove(&manifest_path(&app_dir, n)))?;
                return Ok(go.len());
            }
        }
        self.read_before = read;
        Ok(0)
    }
}

/// Whether `a` is older than `b` by the time it was written, and no further on within one group.
fn is_before(a: &Manifest, b: &Manifest) -> bool {
    a.written_at < b.written_at && (a.group != b.group || a.index <= b.index)
}

/// Deletes the file at `path`, if it is there.
pub(crate) fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether the segment at `path`, which no backup may list, may be deleted: with an uploader only
/// once it is uploaded.
///
/// # Errors
/// As [`Uploads::has_segment`].
pub(super) fn lets_go(uploads: Option<&Uploads>, path: &Path) -> std::io::Result<bool> {
    uploads.map_or(Ok(true), |u| u.has_segment(path))
}

#[cfg(test)]
mod tests {
    use super::super::tests::hash_of;
    use super::super::{self as backup, check_newest, file_name, keep_segment, stored_id};
    use super::super::{Covered, FORMAT};
    use super::*;
    use crate::component::blobs::{BlobRecord, FileSeal};

    const KEY: [u8; 32] = [7; 32];
    const NOW: u64 = 2_000_000_000;
    /// An example of the uploader's state file.
    const EXAMPLE: &str = include_str!("upload-state.json");
    /// A minute after the last time in [`EXAMPLE`].
    const EXAMPLE_NOW: u64 = 1_766_404_980;

    /// What `state` says at `now`, in a process `started` then.
    fn read_at(state: &str, now: u64, started: u64) -> Uploads {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, state).unwrap();
        Uploads::read_at(&path, None, now, started)
    }

    fn says(state: &str, started: u64) -> Result<u64, &'static str> {
        read_at(state, NOW, started).segments
    }

    fn parts(kept_before: u64, at: u64) -> String {
        answered(Some(NOW), kept_before, at)
    }

    fn answered(last: Option<u64>, kept_before: u64, at: u64) -> String {
        let last = last.map_or_else(String::new, |last| format!(r#""answeredAt":{last},"#));
        format!(r#"{{"format":1,{last}"parts":{{"keptBefore":{kept_before},"at":{at}}}}}"#)
    }

    #[test]
    fn an_uploader_works_for_an_hour_after_an_answer_and_is_late_for_seven_days() {
        use Uploader::{Late, OtherUrl, Silent, Works};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let lately = |state: serde_json::Value, now| {
            std::fs::write(&path, state.to_string()).unwrap();
            uploader(&path, "https://manager.test", now)
        };
        let of = |format, url, at: Option<u64>| serde_json::json!({ "format": format, "url": url, "answeredAt": at, "done": {} });
        let (at, week) = (1_000_000, 7 * 86_400);
        let said = || of(1, "https://manager.test", Some(at));
        let hour = at + 3_600;
        let days = [at - 1, at, hour, hour + 1, at + week, at + week + 1];
        assert_eq!(
            days.map(|now| lately(said(), now)),
            [Silent, Works, Works, Late, Late, Silent]
        );
        assert_eq!(lately(of(1, "https://manager.test", None), at), Silent);
        assert_eq!(lately(of(2, "https://manager.test", Some(at)), at), Silent);
        let other = of(1, "https://manager.test/", Some(at));
        assert_eq!(lately(other, at), OtherUrl, "to the letter");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(uploader(&path, "https://manager.test", at), Silent);
    }

    #[test]
    fn the_uploaders_example_reads() {
        let sha256 = ring::digest::digest(&ring::digest::SHA256, EXAMPLE.as_bytes());
        assert_eq!(
            hex::encode(sha256),
            "1b5c30c6545c1f83427da7f63c78f703008185f60751e3d28bb5f53832acdca2"
        );
        let mut uploads = read_at(EXAMPLE, EXAMPLE_NOW, 1);
        assert_eq!(uploads.segments, Ok(1_766_401_200));
        let uploaded_at = |d: &Done| d.2;
        let mut times: Vec<u64> = uploads.done.values().map(uploaded_at).collect();
        times.sort_unstable();
        assert_eq!(times, [1_766_318_460, 1_766_404_860, 1_766_404_860]);
        // The files below come into their directory only now.
        uploads.now = NOW;
        uploads.done.values_mut().for_each(|d| d.2 = NOW);

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("3f1c9a5e7b2d4c60")).unwrap();
        let has = |name: &str, size, mtime_ns| {
            let path = format!("3f1c9a5e7b2d4c60/{name}");
            let file = std::fs::File::create(dir.path().join(&path)).unwrap();
            file.set_len(size).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_nanos(mtime_ns))
                .unwrap();
            uploads.has_file(dir.path(), &path).unwrap()
        };
        let (uploaded, under_way) = ("00000000000000004211.7.snap", "00000000000000004212.7.snap");
        assert!(has(uploaded, 65_536, 1_766_404_805_123_456_789));
        assert!(!has(uploaded, 65_536, 1_766_404_805_123_456_788));
        let manifest = format!("{uploaded}.manifest");
        assert!(has(&manifest, 412, 1_766_404_805_187_654_321));
        assert!(!has(under_way, 66_048, 1_766_404_865_123_456_789));
    }

    #[test]
    fn every_segment_from_the_future_of_an_app_without_a_backup_is_dated_anew_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let ahead = UNIX_EPOCH + Duration::from_secs(NOW + 100);
        for c in ["a", "b"] {
            keep_segment(dir.path(), "app", &KEY, &c.repeat(64), b"x", Some(ahead)).unwrap();
        }
        let uploads = read_at(&parts(500, NOW), NOW, 1);
        let gone = backup::drop_orphans(dir.path(), "app", Duration::ZERO, Some(&uploads));
        assert!(!gone.unwrap());
        let files = std::fs::read_dir(dir.path().join("app").join(backup::SEGMENTS)).unwrap();
        let dated: Vec<_> = files
            .map(|f| f.unwrap().metadata().unwrap().mtime())
            .collect();
        assert_eq!(dated, [NOW as i64; 2]);
    }

    #[test]
    fn a_state_file_counts_for_seven_days_and_not_before_its_time() {
        let at = |at| says(&parts(500, at), 1);
        assert_eq!(at(NOW), Ok(500));
        assert_eq!(at(NOW + 1), Err("inTheFuture"));
        assert_eq!(at(NOW - STATE_MAX_AGE_SECS), Ok(500));
        assert_eq!(at(NOW - STATE_MAX_AGE_SECS - 1), Err("tooOld"));
        let ahead = |at| read_at(&parts(500, at), NOW, 1).looked_ahead();
        assert_eq!((ahead(NOW), ahead(NOW + 1)), (None, Some(NOW + 1)));
        // In milliseconds, say.
        assert_eq!(says(&parts(500_000, 600), 1), Err("tooOld"));
        assert_eq!(says(&parts(NOW * 1000, NOW - 5), 1), Ok(NOW - 5));
    }

    #[test]
    fn a_state_file_counts_for_an_hour_after_the_last_answer() {
        let read = |last| {
            let state = answered(last, 500, NOW).replacen('{', r#"{"done":{"a":[1,2,3]},"#, 1);
            let uploads = read_at(&state, NOW, 1);
            assert!(
                uploads.names("a"),
                "it is known to be uploaded all the same"
            );
            (uploads.segments, uploads.has_any())
        };
        for last in [NOW, NOW - UPLOADS_FAIL_AFTER_SECS] {
            assert_eq!(read(Some(last)), (Ok(500), true), "{last}");
        }
        for last in [
            None,
            Some(0),
            Some(NOW - UPLOADS_FAIL_AFTER_SECS - 1),
            Some(NOW + 1),
        ] {
            assert_eq!(read(last), (Err("noAnswer"), false), "{last:?}");
        }
        let behind = read_at(&answered(Some(NOW + 1), 500, NOW + 1), NOW, 1);
        assert_eq!(behind.looked_ahead(), Some(NOW + 1));
        assert_eq!(behind.no_segment(), Some("inTheFuture"));
    }

    #[test]
    fn a_segment_dated_ahead_waits_for_the_next_look_and_no_longer() {
        let dir = tempfile::tempdir().unwrap();
        let segment = dir.path().join(backup::segment_name(&KEY, "s"));
        let year_ahead = NOW + 31_536_000;
        let at = UNIX_EPOCH + Duration::from_secs(year_ahead);
        let put = |at| {
            keep_segment(dir.path(), "app", &KEY, "s", b"x", at).unwrap();
            let kept = dir.path().join("app").join(backup::SEGMENTS);
            std::fs::rename(kept.join(segment.file_name().unwrap()), &segment).unwrap();
        };
        let dated = || std::fs::metadata(&segment).unwrap().mtime().unsigned_abs();
        put(Some(at));
        assert_eq!(dated(), year_ahead);
        let look = |at, now| {
            let state = read_at(&parts(at, at), now, 1);
            state.has_segment(&segment).unwrap()
        };
        assert!(!look(year_ahead, NOW), "the look is still to come");
        assert_eq!(dated(), year_ahead);
        assert!(!look(NOW, NOW));
        assert_eq!(dated(), NOW);
        assert!(!look(NOW, NOW + 60) && look(NOW + 1, NOW + 60));
    }

    #[test]
    fn a_state_file_that_does_not_say_what_is_uploaded_lets_nothing_go() {
        let unreadable = Err("unreadable");
        for state in ["", "{", "[]", r#"{"parts":{"keptBefore":5,"at":5}}"#] {
            assert_eq!(says(state, 1), unreadable, "{state}");
        }
        let of_format_2 = parts(500, NOW).replace("\"format\":1", "\"format\":2");
        assert_eq!(says(&of_format_2, 1), unreadable);
        assert_eq!(says(&parts(500, NOW).replace("500", "-5"), 1), unreadable);
        assert_eq!(says(r#"{"format":1}"#, 1), Err("noParts"));
        for zero in [parts(0, NOW), parts(500, 0)] {
            assert_eq!(says(&zero, 1), Err("nothingYet"), "{zero}");
        }
        for (state, files) in [
            (parts(500, NOW), 1),
            (parts(500, 1), 1),
            (parts(0, NOW), 0),
            (parts(500, 0), 0),
            (r#"{"format":1}"#.to_owned(), 0),
        ] {
            let done = r#"{"done":{"a":[1,2,3]},"#;
            let state = state.replacen('{', done, 1);
            assert_eq!(read_at(&state, NOW, 1).done.len(), files, "{state}");
        }
        let of_two = parts(500, NOW).replacen('{', r#"{"done":{"a":[1,2]},"#, 1);
        assert_eq!(says(&of_two, 1), unreadable);

        let max = usize::try_from(MAX_STATE_BYTES).unwrap();
        let padded = |len: usize| {
            let state = parts(500, NOW);
            format!("{state}{}", " ".repeat(len - state.len()))
        };
        assert_eq!(says(&padded(max), 1), Ok(500));
        assert_eq!(says(&padded(max + 1), 1), unreadable);
    }

    #[test]
    fn a_state_file_of_an_uploader_to_another_address_lets_nothing_go() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let to = r#"{"url":"https://a.test","done":{"a":[1,2,3]},"#;
        std::fs::write(&path, parts(500, NOW).replacen('{', to, 1)).unwrap();
        let read = |url| {
            let read = Uploads::read_at(&path, url, NOW, 1);
            (read.segments, read.done.len())
        };
        assert_eq!(read(None), (Ok(500), 1), "the node is not told of one");
        assert_eq!(read(Some("https://a.test")), (Ok(500), 1));
        assert_eq!(read(Some("https://a.test/")), (Err("otherUrl"), 0));
    }

    #[test]
    fn a_copy_is_uploaded_once_each_of_its_files_is_and_came_with_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let parts = ["a", "b", "gone"].map(str::to_owned);
        let mut of = Uploads::of(Ok(1));
        of.now = crate::types::now_secs();
        for name in &parts[..2] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            assert!(!has(&of, dir.path(), &parts));
            let m = std::fs::metadata(&path).unwrap();
            let written = m.mtime() * 1_000_000_000 + m.mtime_nsec();
            let _none = (of.done).insert(name.clone(), Done(1, written, of.now + 9));
            of.now += 9;
        }
        assert!(has(&of, dir.path(), &parts));
        of.answered = false;
        assert!(!has(&of, dir.path(), &parts), "the bucket is silent");
        let came = of.has_parts(dir.path(), &parts).unwrap().1;
        let ctime = std::fs::metadata(dir.path().join("b")).unwrap().ctime();
        assert_eq!(i64::try_from(came).unwrap(), ctime);
    }

    fn has(of: &Uploads, dir: &Path, parts: &[String]) -> bool {
        of.has_parts(dir, parts).unwrap().0
    }

    #[test]
    fn a_state_file_that_is_not_there_lets_nothing_go() {
        let dir = tempfile::tempdir().unwrap();
        let read = |path: &Path| Uploads::read_at(path, None, NOW, 1).segments;
        assert_eq!(read(&dir.path().join("none")), Err("unreadable"));
        assert_eq!(read(dir.path()), Err("unreadable"));
    }

    #[test]
    fn what_this_process_wrote_stays_until_the_uploader_looked_since_it_started() {
        let (started, later) = (NOW - 100, NOW - 50);
        assert_eq!(says(&parts(later, started), started), Ok(started));
        assert_eq!(says(&parts(later, later), started), Ok(later));
        assert_eq!(says(&parts(later, later - 1), started), Ok(later - 1));
        assert_eq!(says(&parts(500, started), started), Ok(500));
    }

    #[test]
    fn a_segment_is_as_old_as_the_later_of_its_two_times() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        let set = |secs| {
            let time = UNIX_EPOCH + Duration::from_secs(secs);
            let file = std::fs::File::options().write(true).open(&file).unwrap();
            file.set_modified(time).unwrap();
        };
        let has = |before| Uploads::of(Ok(before)).has_segment(&file).unwrap();
        set(100);
        // By the file system's clock, which may lag this process's.
        let made = u64::try_from(file.metadata().unwrap().ctime()).unwrap();
        assert!(!has(200), "its ctime is now");
        assert!(!has(made) && has(made + 60));
        set(made + 100);
        assert!(!has(made + 60), "its mtime is later");
        assert!(!has(made + 100), "written in that second");
        assert!(has(made + 101));
    }

    #[test]
    fn without_an_uploader_a_segment_goes_and_with_one_only_once_it_is_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        let goes = |segments| lets_go(Some(&Uploads::of(segments)), &file).unwrap();
        assert!(lets_go(None, &file).unwrap());
        assert!(goes(Ok(u64::MAX)));
        assert!(!goes(Ok(1)));
        assert!(!goes(Err("tooOld")));
    }

    /// Adds to `dir` a backup of `app` at `index` of `group`, written at `written_at`, that lists
    /// `segments`; its name.
    fn add(dir: &Path, index: u64, group: u64, written_at: u64, segments: &[&str]) -> String {
        let head = serde_json::json!({ "bundle": "b", "initialized": true, "lastIndex": index });
        let head = crate::stored::row(&head).unwrap();
        let head = (crate::app::rows::HEAD.to_vec(), head);
        let record = BlobRecord {
            size: 1,
            mime: String::new(),
            refs: 1,
            idle_since_ms: 0,
            file: FileSeal {
                sha256: calimero_log::Bytes(vec![9; 32]),
                segments: segments.iter().map(|s| hash_of(s).to_string()).collect(),
                output: false,
                log: false,
                held: false,
                final_refs: 0,
                uploader: None,
                content_type: None,
                sources: Vec::new(),
            },
            uncharged: false,
        };
        let value = crate::stored::row(&record).unwrap();
        let tag = crate::app::rows::CBLOB;
        let files = calimero_log::hidden_state_row(&KEY, group, tag, &[1; 32], &value);
        add_rows(dir, index, group, written_at, &[head, files])
    }

    /// [`add`] of a backup that holds `rows`.
    fn add_rows(
        dir: &Path,
        index: u64,
        group: u64,
        written_at: u64,
        rows: &[(Vec<u8>, Vec<u8>)],
    ) -> String {
        let source = tempfile::tempdir().unwrap();
        let snapshot = source.path().join("source.snap");
        let id = format!("{index}-1-{written_at}");
        calimero_log::write_snapshot_file(&KEY, group, &id, &snapshot, rows).unwrap();
        let manifest = Manifest {
            format: FORMAT,
            merod: "1.0.0".into(),
            release: "1.0.0".into(),
            app: "app".into(),
            group,
            index,
            snapshot_id: id.clone(),
            sha256: String::new(),
            written_at,
            node: 1,
        };
        assert!(backup::write(dir, &KEY, &snapshot, &manifest).unwrap());
        file_name(index, group, &stored_id("app", &id))
    }

    fn keep(dir: &Path, hash: &str) {
        keep_segment(
            dir,
            "app",
            &file_key(&KEY, "app"),
            &hash_of(hash).to_string(),
            b"x",
            None,
        )
        .unwrap();
    }

    /// What a pass finds of the app's backups in `dir`, whose present group is 3.
    fn check(dir: &Path) -> CheckedGroup {
        let covered = Covered {
            app: true,
            subject: "app".to_owned(),
            group: 3,
            index: None,
            fault: None,
        };
        check_newest(dir, &KEY, &covered, None)
    }

    /// The uploader's word that each file of the app's directory is uploaded as it is now, and that
    /// no segment is.
    fn all_done(dir: &Path) -> Uploads {
        let mut uploads = Uploads::of(Err("tooOld"));
        uploads.now = NOW;
        for name in backup::names(&dir.join("app")).unwrap() {
            let path = format!("app/{name}");
            let m = std::fs::metadata(dir.join(&path)).unwrap();
            let mtime_ns = m.mtime() * 1_000_000_000 + m.mtime_nsec();
            let _none = uploads.done.insert(path, Done(m.len(), mtime_ns, NOW));
        }
        uploads
    }

    /// Drops what `uploads` lets go of the app's backups in `dir`. Answers how many it says went,
    /// and the names left there.
    fn drop_with(dir: &Path, uploads: &Uploads) -> (usize, Vec<String>) {
        let mut checked = check(dir);
        let refused = checked.drop_uploaded(dir, "app", &KEY, uploads, || None::<()>);
        assert_eq!(refused.unwrap(), 0);
        let went = checked.drop_uploaded(dir, "app", &KEY, uploads, || Some(()));
        let went = went.unwrap();
        let mut left = backup::names(&dir.join("app")).unwrap();
        left.retain(|n| n != backup::SEGMENTS);
        left.sort();
        (went, left)
    }

    /// The files of the backups `names`.
    fn files(names: &[&String]) -> Vec<String> {
        let mut all: Vec<String> = (names.iter())
            .flat_map(|n| [(*n).clone(), format!("{n}{}", MANIFEST_SUFFIX)])
            .collect();
        all.sort();
        all
    }

    #[test]
    fn the_newest_complete_backup_stays_while_the_newest_waits_for_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        keep(dir, "here");
        let first = add(dir, 1, 3, 100, &["here"]);
        let complete = add(dir, 2, 3, 200, &["here"]);
        let waits = add(dir, 3, 3, 300, &["here", "late"]);
        assert_eq!(
            drop_with(dir, &all_done(dir)),
            (1, files(&[&complete, &waits]))
        );
        assert!(!dir.join("app").join(first).exists());
        assert_eq!(
            drop_with(dir, &all_done(dir)),
            (0, files(&[&complete, &waits]))
        );
        keep(dir, "late");
        assert_eq!(drop_with(dir, &all_done(dir)), (1, files(&[&waits])));
        assert_eq!(drop_with(dir, &all_done(dir)), (0, files(&[&waits])));
    }

    #[test]
    fn a_backup_stays_while_none_of_the_newest_three_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        keep(dir, "here");
        let _old = add(dir, 1, 3, 100, &["here"]);
        let complete = add(dir, 2, 3, 200, &["here"]);
        let late = [3, 4, 5].map(|i| add(dir, i, 3, i * 100, &["late"]));
        assert_eq!(drop_with(dir, &all_done(dir)).0, 0);
        for file in files(&[&late[2]]) {
            std::fs::remove_file(dir.join("app").join(file)).unwrap();
        }
        let left = files(&[&complete, &late[0], &late[1]]);
        assert_eq!(drop_with(dir, &all_done(dir)), (1, left));
    }

    /// A quiet organization is backed up again at the index it has.
    #[test]
    fn an_older_backup_at_the_same_index_goes() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let _old = add(dir, 2, 3, 100, &[]);
        let new = add(dir, 2, 3, 200, &[]);
        assert_eq!(drop_with(dir, &all_done(dir)), (1, files(&[&new])));
    }

    #[test]
    fn nothing_goes_once_a_backup_changed_after_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let _old = add(dir, 1, 3, 100, &[]);
        let new = add(dir, 2, 3, 200, &[]);
        let mut checked = check(dir);
        let mut went = || {
            checked
                .drop_uploaded(dir, "app", &KEY, &all_done(dir), || Some(()))
                .unwrap()
        };
        let bare = dir.join("app").join(file_name(3, 3, "3-1-a"));
        std::fs::write(&bare, b"x").unwrap();
        assert_eq!(went(), 0, "one without a manifest");
        std::fs::remove_file(bare).unwrap();
        std::fs::remove_file(dir.join("app").join(&new)).unwrap();
        assert_eq!(went(), 0, "the newest is gone");
    }

    #[test]
    fn a_backup_goes_only_once_it_and_its_manifest_are_uploaded_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let old = add(dir, 1, 3, 100, &[]);
        let new = add(dir, 2, 3, 200, &[]);
        let both = files(&[&old, &new]);
        let parts_alone = Uploads::of(Ok(u64::MAX));
        assert_eq!(drop_with(dir, &parts_alone), (0, both.clone()));
        for file in files(&[&old]) {
            let path = format!("app/{file}");
            type Change = fn(&mut Done);
            let changes: [(&str, Change); 4] = [
                ("size", |d| d.0 += 1),
                ("time", |d| d.1 += 1),
                ("too old", |d| d.2 = NOW - DONE_MAX_AGE_SECS - 1),
                ("in the future", |d| d.2 = NOW + 1),
            ];
            for (what, change) in changes {
                let mut uploads = all_done(dir);
                change(uploads.done.get_mut(&path).unwrap());
                assert_eq!(drop_with(dir, &uploads), (0, both.clone()), "{file} {what}");
            }
            let mut uploads = all_done(dir);
            let _done = uploads.done.remove(&path).unwrap();
            assert_eq!(drop_with(dir, &uploads), (0, both.clone()), "{file}");
        }
        let mut uploads = all_done(dir);
        (uploads.done.values_mut()).for_each(|d| d.2 = NOW - DONE_MAX_AGE_SECS);
        assert_eq!(drop_with(dir, &uploads), (1, files(&[&new])));
    }

    #[test]
    fn a_backup_brought_back_with_its_old_time_stays_until_it_is_uploaded_again() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let old = add(dir, 1, 3, 100, &[]);
        let new = add(dir, 2, 3, 200, &[]);
        let mut uploads = all_done(dir);
        uploads.now = crate::types::now_secs() + 60;
        let at = |uploads: &mut Uploads, at| uploads.done.values_mut().for_each(|d| d.2 = at);
        let hour_ago = uploads.now - 3600;
        at(&mut uploads, hour_ago);
        assert_eq!(drop_with(dir, &uploads), (0, files(&[&old, &new])));
        let again = uploads.now;
        at(&mut uploads, again);
        assert_eq!(drop_with(dir, &uploads), (1, files(&[&new])));
    }

    #[test]
    fn an_older_backup_is_read_whole_once_while_the_newest_waits_for_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let _old = add(dir, 1, 3, 100, &[]);
        let older = add(dir, 2, 3, 200, &["late"]);
        let _newest = add(dir, 3, 3, 300, &["late"]);
        let mut checked = check(dir);
        let pass = |checked: &mut CheckedGroup| {
            let went = checked.drop_uploaded(dir, "app", &KEY, &all_done(dir), || Some(()));
            assert_eq!(went.unwrap(), 0);
        };
        pass(&mut checked);
        let of = |checked: &CheckedGroup| checked.read_before[0].segments.clone();
        let read = of(&checked);
        assert_eq!(checked.read_before.len(), 1);
        pass(&mut checked);
        assert!(std::sync::Arc::ptr_eq(&read, &of(&checked)));
        // A copy of the same bytes is another file.
        let path = dir.join("app").join(older);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, bytes).unwrap();
        pass(&mut checked);
        assert!(!std::sync::Arc::ptr_eq(&read, &of(&checked)));
    }

    #[test]
    fn a_backup_without_the_apps_state_is_not_the_complete_one() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let good = add(dir, 9, 2, 100, &[]);
        let empty = add_rows(dir, 1, 3, 200, &[]);
        assert_eq!(drop_with(dir, &all_done(dir)), (0, files(&[&good, &empty])));
        let waits = add(dir, 2, 3, 300, &["late"]);
        let all = files(&[&good, &empty, &waits]);
        assert_eq!(drop_with(dir, &all_done(dir)), (0, all));
        keep(dir, "late");
        assert_eq!(drop_with(dir, &all_done(dir)), (2, files(&[&waits])));
    }

    /// Two of an earlier group: the one written last holds less of it than the other.
    #[test]
    fn a_backup_further_on_in_its_group_stays_though_it_was_written_earlier() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let further = add(dir, 5, 2, 100, &[]);
        let complete = add(dir, 4, 2, 200, &[]);
        let waits = add(dir, 1, 3, 300, &["late"]);
        let all = files(&[&further, &complete, &waits]);
        assert_eq!(drop_with(dir, &all_done(dir)), (0, all));
        keep(dir, "late");
        assert_eq!(drop_with(dir, &all_done(dir)), (2, files(&[&waits])));
    }

    #[test]
    fn nothing_goes_while_a_backup_does_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        keep(dir, "here");
        let _old = add(dir, 1, 3, 100, &["here"]);
        let _complete = add(dir, 2, 3, 200, &["here"]);
        let damaged = add(dir, 3, 3, 300, &["here"]);
        let _waits = add(dir, 4, 3, 400, &["late"]);
        let app = dir.join("app");
        let change = |path: &Path| {
            let good = std::fs::read(path).unwrap();
            std::fs::write(path, b"x").unwrap();
            assert_eq!(drop_with(dir, &all_done(dir)).0, 0, "{}", path.display());
            std::fs::write(path, good).unwrap();
        };
        change(&app.join(&damaged));
        change(&manifest_path(&app, &damaged));
        assert_eq!(drop_with(dir, &all_done(dir)).0, 2);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_goes_while_the_segments_do_not_list() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        keep(dir, "here");
        let _old = add(dir, 1, 3, 100, &["here"]);
        let _new = add(dir, 2, 3, 200, &["here"]);
        let (mut checked, uploads) = (check(dir), all_done(dir));
        let mode = |of: &Path, m| {
            std::fs::set_permissions(of, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let app = dir.join("app");
        for unlisted in [app.join(backup::SEGMENTS), app.clone()] {
            mode(&unlisted, 0o300); // proves nothing as root, who reads it all the same
            let went = checked.drop_uploaded(dir, "app", &KEY, &uploads, || Some(()));
            mode(&unlisted, 0o700);
            assert!(went.is_err(), "{}", unlisted.display());
            assert_eq!(backup_names(&app).unwrap().len(), 3);
        }
        assert_eq!(drop_with(dir, &uploads).0, 1);
    }

    #[test]
    fn nothing_goes_where_the_newest_is_not_clear() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let _old = add(dir, 1, 3, 100, &[]);
        let _new = add(dir, 5, 3, 200, &[]);
        // Of an earlier group, and without a manifest: it may be of any time.
        let unsaid = dir.join("app").join(file_name(9, 2, "9-1-a"));
        std::fs::write(&unsaid, b"x").unwrap();
        assert_eq!(drop_with(dir, &all_done(dir)).0, 0);
        std::fs::remove_file(unsaid).unwrap();
        // Written later at a lower index.
        let _behind = add(dir, 4, 3, 300, &[]);
        assert_eq!(drop_with(dir, &all_done(dir)).0, 0);
    }

    #[test]
    fn an_earlier_groups_backup_goes_by_its_time_and_a_later_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let _earlier = add(dir, 90, 2, 100, &[]);
        let new = add(dir, 1, 3, 200, &[]);
        let later = add(dir, 95, 2, 300, &[]);
        assert_eq!(drop_with(dir, &all_done(dir)), (1, files(&[&new, &later])));
    }

    #[test]
    fn a_manifest_left_of_a_deleted_backup_goes_too() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let old = add(dir, 1, 3, 100, &[]);
        let new = add(dir, 2, 3, 200, &[]);
        std::fs::remove_file(dir.join("app").join(old)).unwrap();
        assert_eq!(drop_with(dir, &all_done(dir)), (1, files(&[&new])));
    }
}
