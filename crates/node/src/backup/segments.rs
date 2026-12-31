//! The bytes of an app's files beside its backups: the segments kept, which a backup lists, which
//! wait to be copied, and when one goes.
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/operator/#backups)

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use calimero_log::state_copy::COPY_FORMAT;
use calimero_log::store::Sealer;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::copy::Copy;
use super::manifest::read_manifest;
use super::uploads::{lets_go, Uploads};
use super::{app_names, names, naming, open_file, put_file, put_file_written, read_at_most, tag};
use crate::component::parse_hex32;

/// Where the bytes of an app's files are kept, in the app's directory beside its backups: one
/// file per segment, named by [`segment_name`].
pub const SEGMENTS: &str = "segments";

/// The segments no longer in the newest backup, each with when that backup was written.
pub(super) const UNLISTED: &str = ".unlisted";

/// The segments a backup lists and [`SEGMENTS`] lacks ([`Waiting`]), sealed: it names their hashes.
pub(super) const WAITING: &str = ".waiting";

/// A segment's hash, hex where it is written: an app may list 100,000, and a pass holds them all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct SegmentHash(pub(super) [u8; 32]);

impl SegmentHash {
    /// `None`: `hash` is not one in hex.
    pub(crate) fn parse(hash: &str) -> Option<Self> {
        parse_hex32(hash).map(Self)
    }

    pub(crate) const fn to_bytes(self) -> [u8; 32] {
        self.0
    }
}

impl TryFrom<String> for SegmentHash {
    type Error = eyre::Report;

    fn try_from(hash: String) -> Result<Self, Self::Error> {
        Self::parse(&hash).ok_or_else(|| eyre::eyre!("{hash:?} is not a segment's hash"))
    }
}

impl From<SegmentHash> for String {
    fn from(hash: SegmentHash) -> Self {
        hex::encode(hash.0)
    }
}

impl std::fmt::Display for SegmentHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

/// When the first and the last backup that list a segment were written.
pub(crate) type Span = (u64, u64);

/// The backups of an app that are not complete: a segment they list is not copied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Waiting {
    /// The segments not copied yet, by hash.
    pub(crate) segments: BTreeMap<SegmentHash, Span>,
    /// For segments that were gone before they were copied.
    pub(crate) lost: BTreeSet<Span>,
}

impl Waiting {
    pub(crate) fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.lost.is_empty()
    }

    /// Adds what `other` has: each segment from the first backup of either to the last.
    pub(crate) fn add(&mut self, other: Self) {
        for (hash, (first, last)) in other.segments {
            let span = self.segments.entry(hash).or_insert((first, last));
            *span = (span.0.min(first), span.1.max(last));
        }
        self.lost.extend(other.lost);
    }

    /// Whether the backup written at `written_at` is not complete.
    pub(super) fn marks(&self, written_at: u64) -> bool {
        (self.segments.values().chain(&self.lost))
            .any(|(a, b)| (*a.min(b)..=*a.max(b)).contains(&written_at)) // a clock may go back
    }
}

/// A kept list of [`UNLISTED`] or [`WAITING`] segments is never larger.
const MAX_NOTE_BYTES: u64 = 64 * 1024 * 1024;

/// A kept segment file is never larger: a segment, sealed.
pub(super) const MAX_SEGMENT_FILE_BYTES: u64 = crate::files::SEGMENT_BYTES as u64
    + (crate::files::SEGMENT_BYTES.div_ceil(crate::files::CHUNK_BYTES) * crate::files::TAG_BYTES)
        as u64;

/// The name segment `hash` of an app's files is kept under: a MAC of the hash under the app's file
/// key.
#[must_use]
pub fn segment_name(file_key: &[u8; 32], hash: &str) -> String {
    hex::encode(segment_tag(file_key, hash))
}

pub(super) fn segment_tag(file_key: &[u8; 32], hash: &str) -> [u8; 32] {
    tag(file_key, format!("calimero.backup.segment-name.v1|{hash}"))
}

/// The names of the segments kept for `app_id` in `dir`.
pub(crate) fn kept_segments(dir: &Path, app_id: &str) -> std::io::Result<HashSet<String>> {
    Ok(names(&dir.join(app_id).join(SEGMENTS))?
        .into_iter()
        .collect())
}

/// Keep segment `hash` of `app_id`'s files in `dir`, sealed under a key derived from the app's
/// file key, as on the recovery disk: the same bytes on every node. Where `at` is given, it says
/// that it was last written then.
pub(crate) fn keep_segment(
    dir: &Path,
    app_id: &str,
    file_key: &[u8; 32],
    hash: &str,
    bytes: &[u8],
    at: Option<SystemTime>,
) -> eyre::Result<()> {
    #[cfg(feature = "testing")]
    crate::testing::backup_file_write(dir);
    let segments = dir.join(app_id).join(SEGMENTS);
    std::fs::create_dir_all(&segments)?;
    let sealed = crate::node::recovery_disk::seal_segment(file_key, hash, bytes)?;
    put_file_written(&segments, &segment_name(file_key, hash), &sealed, at)
}

/// Segment `hash` as [`keep_segment`] kept it in the app directory `app_dir`; `None`: it is not
/// there, or is not that segment.
pub(crate) fn kept_segment(app_dir: &Path, file_key: &[u8; 32], hash: &str) -> Option<Vec<u8>> {
    let path = app_dir.join(SEGMENTS).join(segment_name(file_key, hash));
    let sealed = read_at_most(&path, MAX_SEGMENT_FILE_BYTES).ok()??;
    crate::node::recovery_disk::open_segment(file_key, hash, &sealed)
}

/// The note `name` in `at`: `None` when there is none, `Some(None)` when it is too large.
pub(super) fn read_note(at: &Path, name: &str) -> std::io::Result<Option<Option<Vec<u8>>>> {
    use std::io::ErrorKind::{NotADirectory, NotFound};

    let path = at.join(name);
    match read_at_most(&path, MAX_NOTE_BYTES) {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(None),
        Err(e) => Err(naming(&path, &e)),
        Ok(noted) => Ok(Some(noted)),
    }
}

/// The segments in `at` noted as [`UNLISTED`], none when there is no such note.
fn unlisted(at: &Path) -> std::io::Result<BTreeMap<String, u64>> {
    Ok(read_note(at, UNLISTED)?
        .flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default())
}

/// Before a backup that lists the segments `listed` (by file name) is written: note that they are
/// listed again, so that [`prune_segments`] counts from anew for them.
pub(crate) fn list_again(
    dir: &Path,
    app_id: &str,
    listed: impl Iterator<Item = String>,
) -> eyre::Result<()> {
    let at = dir.join(app_id).join(SEGMENTS);
    let mut noted = unlisted(&at)?;
    let before = noted.len();
    for name in listed {
        let _noted = noted.remove(&name);
    }
    if noted.len() < before {
        put_file(&at, UNLISTED, &serde_json::to_vec(&noted)?)?;
    }
    Ok(())
}

/// Delete the segments in `at` that the newest backup does not list (`listed`, by file name) once every backup
/// that may list them is gone and `uploads` lets them go: a segment is noted with when the latest
/// backup there was `written`, and goes when the oldest left was written after that. The newest may
/// not be the latest: a clock may go back.
pub(super) fn prune_segments(
    at: &Path,
    listed: impl Fn(&str) -> bool,
    written: Option<Span>,
    uploads: Option<&Uploads>,
) -> eyre::Result<()> {
    let Some((oldest, latest)) = written else {
        return Ok(());
    };
    let before = unlisted(at)?;
    let mut now = BTreeMap::new();
    for name in names(at)? {
        if name.starts_with('.') || listed(&name) {
            continue;
        }
        let since = before.get(&name).copied().unwrap_or(latest);
        if oldest > since && lets_go(uploads, &at.join(&name))? {
            std::fs::remove_file(at.join(&name))?;
        } else {
            let _none = now.insert(name, since);
        }
    }
    if now != before {
        put_file(at, UNLISTED, &serde_json::to_vec(&now)?)?;
    }
    Ok(())
}

/// Delete the segments of `app_id` in `dir` when no backup is beside them, once nothing changed
/// there for `age` (whoever brings a backup may bring its segments first) and `uploads` lets every
/// one go. Answers whether it did.
pub(crate) fn drop_orphans(
    dir: &Path,
    app_id: &str,
    age: Duration,
    uploads: Option<&Uploads>,
) -> eyre::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;

    let app_dir = dir.join(app_id);
    let at = app_dir.join(SEGMENTS);
    if !at.is_dir() || !holds_no_backup(names(&app_dir))? {
        return Ok(false);
    }
    for path in [&app_dir, &at] {
        let changed = Duration::from_secs(std::fs::metadata(path)?.ctime().try_into()?);
        let since = SystemTime::now().duration_since(UNIX_EPOCH + changed);
        if since.unwrap_or_default() < age {
            return Ok(false);
        }
    }
    // Each is looked at, which dates one from the future anew: else one more of them an attempt.
    let mut all = true;
    for name in names(&at)?.iter().filter(|n| !n.starts_with('.')) {
        all &= lets_go(uploads, &at.join(name))?;
    }
    if !all {
        return Ok(false);
    }
    std::fs::remove_dir_all(&at)?;
    Ok(true)
}

/// Whether an app's directory that `listed` so holds nothing but its segments and the node's notes.
pub(super) fn holds_no_backup(listed: std::io::Result<Vec<String>>) -> std::io::Result<bool> {
    Ok(listed?.iter().all(|n| n == SEGMENTS || n.starts_with('.')))
}

fn waiting_sealer(cluster_key: &[u8; 32]) -> Sealer {
    Sealer::new(&tag(cluster_key, "calimero.backup.waiting.v1"))
}

/// Keep the segments that wait to be copied for `app_id` in `dir`, over a restart of the node.
pub(crate) fn note_waiting(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    waiting: &Waiting,
) -> eyre::Result<()> {
    let at = dir.join(app_id).join(SEGMENTS);
    if waiting.is_empty() {
        return match std::fs::remove_file(at.join(WAITING)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(&at)?;
    let sealed =
        waiting_sealer(cluster_key).seal(app_id.as_bytes(), &serde_json::to_vec(waiting)?)?;
    put_file(&at, WAITING, &sealed)
}

/// What [`note_waiting`] kept for `app_id` in `dir`, `None` also when it does not open.
///
/// # Errors
/// It is there and does not read.
pub(crate) fn waiting_of(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
) -> std::io::Result<Option<Waiting>> {
    let Some(kept) = read_note(&dir.join(app_id).join(SEGMENTS), WAITING)? else {
        return Ok(None);
    };
    let opened = kept
        .and_then(|sealed| {
            let sealer = waiting_sealer(cluster_key);
            sealer.open(app_id.as_bytes(), &sealed).ok()
        })
        .and_then(|plain| serde_json::from_slice(&plain).ok());
    if opened.is_none() {
        warn!(app = %app_id, "the list of file bytes that wait for a backup does not open; those only an older backup lists may be missing from it");
    }
    Ok(opened)
}

/// [`waiting_of`] every app with one in `dir`, and the apps whose does not read.
///
/// # Errors
/// `dir` does not list.
pub(crate) fn all_waiting(
    dir: &Path,
    cluster_key: &[u8; 32],
) -> std::io::Result<(BTreeMap<String, Waiting>, BTreeSet<String>)> {
    let (mut all, mut unread) = (BTreeMap::new(), BTreeSet::new());
    for app in app_names(dir)? {
        match waiting_of(dir, cluster_key, &app) {
            Ok(Some(waits)) => {
                let _none = all.insert(app, waits);
            }
            Ok(None) => {}
            Err(e) => {
                warn!(app = %app, error_kind = ?e.kind(), "the list of file bytes that wait for a backup does not read; the node deletes no file bytes until it does");
                let _new = unread.insert(app);
            }
        }
    }
    Ok((all, unread))
}

/// The segments backup `name` in `app_dir` lists, if it is the file its manifest names and every
/// frame of it opens, read once from the disk.
pub(crate) fn opens_whole(
    app_dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
    app: bool,
) -> eyre::Result<Option<Arc<[SegmentHash]>>> {
    let Some(m) = read_manifest(app_dir, cluster_key, app_id, name)? else {
        return Ok(None);
    };
    let path = app_dir.join(name);
    if m.format == COPY_FORMAT {
        // Only the system group's reads as a backup, and its state lists no files.
        let found = super::find(
            app_dir.parent().unwrap_or(app_dir),
            cluster_key,
            app_id,
            name,
        )?;
        let _rows = Copy::of_backup(cluster_key, &found)?.rows(cluster_key, |_, _| Ok(()))?;
        return Ok(Some(Arc::default()));
    }
    let (segments, sha256) = listed_segments(cluster_key, m.group, &m.snapshot_id, &path, app)?;
    Ok((sha256 == m.sha256).then_some(segments))
}

/// Read the snapshot file at `path` whole, once: the segments of the files its state lists, none
/// for a group that is not an app's, and the file's SHA-256, hex.
///
/// # Errors
/// A frame, a row or a file's record does not open.
pub(crate) fn listed_segments(
    cluster_key: &[u8; 32],
    group: u64,
    snapshot_id: &str,
    path: &Path,
    app: bool,
) -> eyre::Result<(Arc<[SegmentHash]>, String)> {
    let mut all = HashSet::new();
    let mut file = Hashed {
        file: open_file(path)?,
        read: ring::digest::Context::new(&ring::digest::SHA256),
    };
    calimero_log::read_snapshot_rows(cluster_key, group, snapshot_id, &mut file, |row| {
        if app {
            for hash in crate::node::recovery_disk::segments_of_row(&row)? {
                let _new = all.insert(SegmentHash::try_from(hash)?);
            }
        }
        Ok(())
    })?;
    Ok((all.into_iter().collect(), hex::encode(file.read.finish())))
}

/// A file, and the digest of what was read of it.
struct Hashed {
    file: std::fs::File,
    read: ring::digest::Context,
}

impl Read for Hashed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        self.read.update(&buf[..n]);
        Ok(n)
    }
}
