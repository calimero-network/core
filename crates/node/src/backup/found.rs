//! Finds a backup in a directory: the one a name says, the newest where nothing contradicts it, or
//! those to take instead of one refused.
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/operator/#backups)

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use calimero_log::state_copy::COPY_FORMAT;
use tracing::{info, warn};

use super::checked::{stamp, Seen};
use super::manifest::{
    bad, check_release, manifest_path, not_the_one, parse_name, read_manifest, BackupError,
    Manifest, MANIFEST_SUFFIX, UNPROVEN,
};
use super::segments::{waiting_of, Span};
use super::{copy, file_sha256, names};

/// The backups of `app_id` in `dir` a restore refused for `refused` may take instead, the best
/// first: the next ones written after it, then the ones before it, and last those [`Waiting`](super::Waiting)
/// marks as not complete; the caller still checks the one it names.
pub(crate) fn instead_of(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    refused: &Found,
) -> Vec<String> {
    let at = dir.join(app_id);
    let marked = waiting_of(dir, cluster_key, app_id);
    let marked = marked.ok().flatten().unwrap_or_default();
    let mut good: Vec<(u64, u64, String)> = (backup_names(&at).unwrap_or_default().into_iter())
        .filter(|name| parse_name(name).is_some_and(|(_, group, _)| group == refused.group))
        .filter_map(|name| {
            let m = read_manifest(&at, cluster_key, app_id, &name).ok()??;
            Some((m.written_at, m.index, name))
        })
        .collect();
    good.sort();
    let here = good.iter().position(|(.., name)| *name == refused.name);
    // A built state lies elsewhere: its place among them is by the time it is of.
    let of = refused.manifest.as_ref().map(|m| (m.written_at, m.index));
    let place = || of.map(|of| good.partition_point(|(at, index, _)| (*at, *index) <= of));
    let Some((before, after)) = here.map(|n| (n, n + 1)).or_else(|| place().map(|n| (n, n))) else {
        return Vec::new();
    };
    let near = (good.iter().skip(after)).chain(good.iter().take(before).rev());
    let (last, first): (Vec<_>, Vec<_>) =
        near.partition(|(written_at, ..)| marked.marks(*written_at));
    (first.into_iter().chain(last))
        .map(|(.., name)| name.clone())
        .collect()
}

/// The backups of `refused`'s group at a higher index whose manifest this release does not read,
/// or that have none: [`instead_of`] leaves them out, though they may be good.
pub(crate) fn unread_after(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    refused: &Found,
) -> Vec<String> {
    let at = dir.join(app_id);
    let mut unread: Vec<(u64, String)> = (backup_names(&at).unwrap_or_default().into_iter())
        .filter_map(|name| {
            let (index, group, _) = parse_name(&name)?;
            let newer = group == refused.group && index > refused.index;
            let read = || matches!(read_manifest(&at, cluster_key, app_id, &name), Ok(Some(_)));
            (newer && !read()).then_some((index, name))
        })
        .collect();
    unread.sort();
    unread.into_iter().map(|(_, name)| name).collect()
}

/// One row of an app's state: `(key, value)`.
pub type Row = (Vec<u8>, Vec<u8>);

/// The newest snapshot of `app_id` under `dir`: its applied index, and the
/// rows of the app's state (`(key, value)`, the log's own layout).
pub fn latest(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
) -> eyre::Result<Option<(u64, Vec<Row>)>> {
    let found = match find_newest(dir, cluster_key, app_id, |_, _| true) {
        Err(BackupError::NotFound(_)) => return Ok(None),
        found => found?,
    };
    let (group, id) = (found.group, &found.snapshot_id);
    let mut rows = Vec::new();
    calimero_log::read_snapshot_file(cluster_key, group, id, &found.path, |k, v| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(())
    })?;
    Ok(Some((found.index, rows)))
}

/// A backup file found, checked against its manifest.
#[derive(Clone, Debug)]
pub struct Found {
    pub path: PathBuf,
    /// Whose backup it is: an app's id, or a system family group's subject.
    pub subject: String,
    /// The snapshot file's name in the subject's backup directory.
    pub name: String,
    pub index: u64,
    /// The group the snapshot's frames and rows are sealed for.
    pub group: u64,
    pub snapshot_id: String,
    /// SHA-256 of the file, hex.
    pub sha256: String,
    /// `None`: format 0, a backup written before manifests.
    pub manifest: Option<Manifest>,
}

impl Found {
    /// The backup format it was written in.
    #[must_use]
    pub fn format(&self) -> u32 {
        self.manifest.as_ref().map_or(0, |m| m.format)
    }

    /// Whether it is a state built from backups that nothing proves.
    #[must_use]
    pub fn is_unproven(&self) -> bool {
        self.snapshot_id.ends_with(UNPROVEN)
    }

    /// Refuse a backup a newer `merod` than `own` wrote: its state may hold
    /// what this release does not know, and would drop.
    ///
    /// # Errors
    /// [`BackupError::NewerRelease`].
    pub fn check_release(&self, own: &str) -> Result<(), BackupError> {
        let Some(m) = &self.manifest else {
            return Ok(());
        };
        check_release(&format!("{}/{}", self.subject, self.name), &m.merod, own)
    }
}

/// A backup whose manifest opened.
#[derive(Clone, Debug)]
pub(super) struct Candidate {
    pub(super) written_at: u64,
    group: u64,
    pub(super) index: u64,
    pub(super) name: String,
}

impl std::fmt::Display for Candidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            written_at,
            index,
            name,
            ..
        } = self;
        write!(f, "{name} (index {index}, written at {written_at})")
    }
}

/// What a directory holds of one group.
#[derive(Default)]
struct OfGroup {
    good: Vec<Candidate>,
    /// The one at the highest index whose manifest did not open: index, name and why.
    unread: Option<(u64, String, String)>,
}

impl OfGroup {
    /// Its newest backup: the one at the highest index, as long as none was written later. A node
    /// that was behind writes an older state later, and a founding starts a log again, so where the
    /// two disagree neither is taken; nor is any while the highest has no manifest that opens.
    fn newest(self, subject: &str) -> Result<Option<Candidate>, BackupError> {
        let highest = self.good.iter().max_by_key(|c| (c.index, c.written_at));
        let above = |i: u64| highest.is_none_or(|h| i > h.index);
        if let Some((_, _, why)) = self.unread.filter(|(i, ..)| above(*i)) {
            return Err(BackupError::Bad(format!(
                "the backup at the highest log index is not good: {why}; or move it out of the \
                 directory"
            )));
        }
        let latest = self.good.iter().max_by_key(|c| (c.written_at, c.index));
        match latest.zip(highest) {
            Some((latest, highest)) if latest.index < highest.index => Err(BackupError::Unclear {
                subject: subject.to_owned(),
                latest: latest.to_string(),
                highest: highest.to_string(),
            }),
            found => Ok(found.map(|(latest, _)| latest.clone())),
        }
    }
}

/// The newest backup of `subject`, of those that `counts` (by group and name). A restore moves an
/// app to a group whose log starts again, so indexes compare only within a group
/// ([`OfGroup::newest`]); between groups the one whose newest was written last is taken, on a tie
/// the higher group. A manifest counts without its file: there was a backup. `seen` is what the
/// manifests that opened before said; answers it as it is now, and when the oldest and the latest
/// backup of any group were written (`None`: one does not say).
///
/// # Errors
/// [`BackupError::NotFound`] only where the directory is not there, or lists no backup that
/// counts; else a directory that does not list, a backup that does not open, one in an unknown
/// format, or no clear newest.
pub(super) fn newest(
    dir: &Path,
    cluster_key: &[u8; 32],
    subject: &str,
    counts: impl Fn(u64, &str) -> bool,
    seen: &Seen,
    pass_over_copies: bool,
) -> (Seen, Option<Span>, Result<Candidate, BackupError>) {
    let at = dir.join(subject);
    let mut now = Seen::new();
    let mut written = Some((u64::MAX, 0));
    let mut groups: BTreeMap<u64, OfGroup> = BTreeMap::new();
    let names = match backup_names(&at) {
        Ok(names) => names,
        Err(e) => {
            let e = bad(subject, format_args!("the directory does not list: {e}"));
            return (now, None, Err(e));
        }
    };
    for name in names {
        let Some((index, group, _id)) = parse_name(&name) else {
            continue;
        };
        let stamp = stamp(manifest_path(&at, &name)).map(|s| {
            let mut h = DefaultHasher::new();
            s.hash(&mut h);
            h.finish()
        });
        let known = stamp.and_then(|s| seen.get(&s).copied());
        let wanted = counts(group, &name);
        let written_at = match known {
            Some(w) => Ok(w),
            None => match read_manifest(&at, cluster_key, subject, &name) {
                // Its state may list files too: no one may say when the last that did is gone.
                Err(BackupError::UnknownFormat { format, .. })
                    if pass_over_copies && format == COPY_FORMAT =>
                {
                    written = None;
                    continue;
                }
                Err(e @ (BackupError::UnknownFormat { .. } | BackupError::NewerRelease { .. }))
                    if wanted =>
                {
                    return (now, None, Err(e));
                }
                Ok(Some(m)) => Ok(m.written_at),
                Ok(None) => Err(format!(
                    "{subject}/{name}: it has no manifest, so nothing proves which index it is \
                     at; copy its {MANIFEST_SUFFIX} file beside it"
                )),
                Err(e) => Err(e.to_string()),
            },
        };
        if let (Some(s), Ok(w)) = (stamp, &written_at) {
            let _none = now.insert(s, *w);
        }
        written = (written.zip(written_at.as_ref().ok()))
            .map(|((oldest, latest), w)| (oldest.min(*w), latest.max(*w)));
        if !wanted {
            continue;
        }
        let of = groups.entry(group).or_default();
        match written_at {
            Ok(written_at) => of.good.push(Candidate {
                written_at,
                group,
                index,
                name,
            }),
            Err(why) => of.unread = of.unread.take().max(Some((index, name, why))),
        }
    }
    let each: Result<Vec<_>, _> = groups.into_values().map(|g| g.newest(subject)).collect();
    let found = each.and_then(|each| {
        let mut each: Vec<Candidate> = each.into_iter().flatten().collect();
        each.sort_by_key(|c| (c.written_at, c.group));
        let last = each
            .pop()
            .ok_or_else(|| BackupError::NotFound(format!("of {subject}")))?;
        if !each.is_empty() {
            let earlier: Vec<u64> = each.iter().map(|c| c.group).collect();
            info!(
                subject,
                group = last.group,
                ?earlier,
                "took the group backed up last"
            );
        }
        Ok(last)
    });
    (now, written, found)
}

/// The names of the backup files `at` holds, or held: a manifest left without its file counts.
/// None when nothing is at `at`.
pub(super) fn backup_names(at: &Path) -> std::io::Result<BTreeSet<String>> {
    let stem = |name: String| match name.strip_suffix(MANIFEST_SUFFIX) {
        Some(stem) => stem.to_owned(),
        None => name,
    };
    Ok(names(at)?.into_iter().map(stem).collect())
}

/// The newest backup of `subject` under `dir`, of those that `counts` (by group and name), checked
/// as [`find`] checks one.
///
/// # Errors
/// As [`find`], or nothing says for certain which backup is the newest.
/// [`BackupError::NotFound`] only where there is none.
pub fn find_newest(
    dir: &Path,
    cluster_key: &[u8; 32],
    subject: &str,
    counts: impl Fn(u64, &str) -> bool,
) -> Result<Found, BackupError> {
    let (_seen, _written, newest) = newest(dir, cluster_key, subject, counts, &Seen::new(), false);
    let misnamed = backup_names(&dir.join(subject))
        .unwrap_or_default()
        .iter()
        .filter(|n| !n.starts_with('.') && n.contains(".snap") && parse_name(n).is_none())
        .filter(|n| !n.ends_with(copy::PROOF_SUFFIX))
        .count();
    if misnamed > 0 {
        warn!(
            subject,
            files = misnamed,
            "files that look like backups but are not named as one were passed over; if one was \
             renamed, give it back its name"
        );
    }
    let name = newest?.name;
    find(dir, cluster_key, subject, &name).map_err(|e| match e {
        BackupError::NotFound(_) => bad(
            &format!("{subject}/{name}"),
            "its manifest is there, but not the file; copy the file beside it, or move the \
             manifest out of the directory",
        ),
        e => e,
    })
}

/// Find the backup `name` of `app_id` under `dir`, and check it against its manifest: the
/// manifest opens under this cluster's key for this app and file name, its format is one this
/// release reads, and it names the file's index, group, snapshot and SHA-256. A file without a
/// manifest is format 0, judged by its name alone, whose index its snapshot id must start with
/// (reading the file proves that id; the caller checks that its group is the app's).
///
/// # Errors
/// No such backup, a manifest that does not open or match, or an unknown format.
pub fn find(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
) -> Result<Found, BackupError> {
    let mut found = find_unread(dir, cluster_key, app_id, name)?;
    let file = format!("{app_id}/{name}");
    found.sha256 = file_sha256(&found.path).map_err(|e| bad(&file, e))?;
    if (found.manifest.as_ref()).is_some_and(|m| m.sha256 != found.sha256) {
        return Err(not_the_one(&file));
    }
    Ok(found)
}

/// [`find`] without reading the file: `sha256` is what its manifest says, empty without one.
///
/// # Errors
/// As [`find`], but for a file that is not the one its manifest names.
pub fn find_unread(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
) -> Result<Found, BackupError> {
    let app_dir = dir.join(app_id);
    let file = format!("{app_id}/{name}");
    let (index, group, snapshot_id) = parse_name(name)
        .ok_or_else(|| BackupError::Bad(format!("{name:?} is not a backup file name")))?;
    let path = app_dir.join(name);
    let is_file = match std::fs::metadata(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(bad(&file, e)),
        there => there.is_ok_and(|m| m.is_file()),
    };
    if !is_file {
        return Err(BackupError::NotFound(format!("of {app_id} named {name}")));
    }
    let manifest = read_manifest(&app_dir, cluster_key, app_id, name)?;
    if manifest.is_none() && snapshot_id.split('-').next() != Some(index.to_string().as_str()) {
        return Err(bad(
            &file,
            "it has no manifest, and its name gives another index than its snapshot's",
        ));
    }
    let sha256 = (manifest.as_ref()).map_or_else(String::new, |m| m.sha256.clone());
    Ok(Found {
        path,
        subject: app_id.to_owned(),
        name: name.to_owned(),
        index,
        group,
        snapshot_id: snapshot_id.to_owned(),
        sha256,
        manifest,
    })
}

/// What `find` answers in the first of `dirs` that holds one.
///
/// # Errors
/// As `find`, of the first directory that holds one, else of the first.
pub fn find_in(
    dirs: &[PathBuf],
    find: impl Fn(&Path) -> Result<Found, BackupError>,
) -> Result<Found, BackupError> {
    let mut none = None;
    for dir in dirs {
        match find(dir) {
            Err(e @ BackupError::NotFound(_)) => none = none.or(Some(e)),
            found => return found,
        }
    }
    Err(none.unwrap_or_else(|| BackupError::NotFound("of the app".to_owned())))
}
