//! A backup's name and its sealed manifest: what it says of the file beside it, and why a backup is
//! not restored ([`BackupError`]).
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/storage/#backups)

use std::path::{Path, PathBuf};

use calimero_log::state_copy::COPY_FORMAT;
use calimero_log::store::Sealer;
use serde::{Deserialize, Serialize};

use super::{read_at_most, tag, SYSTEM};

/// A backup's file name: the index it is at, the app's group, the snapshot.
#[must_use]
pub fn file_name(index: u64, group: u64, snapshot_id: &str) -> String {
    format!("{index:020}.{group}.{snapshot_id}.snap")
}

/// The backup format this release writes: a snapshot file and its sealed
/// [`Manifest`]. Format 0 is a snapshot file alone, as releases before
/// manifests wrote it; this release reads both.
pub const FORMAT: u32 = 1;

/// What a manifest's file name ends with, beside its snapshot's.
pub const MANIFEST_SUFFIX: &str = ".manifest";

/// A backup file name's longest form: `{index:020}.{group}.{snapshot}.snap`.
pub const MAX_NAME_LEN: usize = 160;

/// A manifest is never larger: a few short fields, sealed.
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
pub(super) const MANIFEST_MAGIC: &[u8] = b"calimero.backup-manifest.v1\n";
pub(super) const MANIFEST_LABEL: &str = "calimero.backup.manifest.v1";

/// What a backup records about itself (sealed beside the snapshot file as
/// `{name}.manifest`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    /// The backup format ([`FORMAT`]); a release reads the formats up to its own.
    pub format: u32,
    /// The `merod` release that wrote it: a node of an older one does not restore it
    /// ([`Found::check_release`](super::Found::check_release)). `0.0.0` counts as older than any release.
    pub merod: String,
    /// The mero-tee release the writing node attested.
    pub release: String,
    pub app: String,
    pub group: u64,
    /// The app log's applied index the snapshot is at.
    pub index: u64,
    pub snapshot_id: String,
    /// SHA-256 of the snapshot file, hex.
    pub sha256: String,
    /// When it was written, Unix seconds.
    pub written_at: u64,
    /// The node that wrote it.
    pub node: u64,
}

/// What any manifest says first, whatever its format: read before the rest,
/// so a newer format is named as such rather than refused as malformed.
#[derive(Deserialize)]
pub(super) struct ManifestHead {
    pub(super) format: u32,
    #[serde(default)]
    pub(super) merod: String,
}

pub(super) fn manifest_sealer(cluster_key: &[u8; 32]) -> Sealer {
    Sealer::new(&tag(cluster_key, MANIFEST_LABEL))
}

pub(super) fn manifest_aad(app: &str, name: &str) -> Vec<u8> {
    let mut aad = MANIFEST_MAGIC.to_vec();
    aad.extend_from_slice(&u32::try_from(app.len()).unwrap_or(u32::MAX).to_be_bytes());
    aad.extend_from_slice(app.as_bytes());
    aad.extend_from_slice(name.as_bytes());
    aad
}

/// `manifest` sealed for the snapshot file `name` of its app.
pub fn seal_manifest(
    cluster_key: &[u8; 32],
    name: &str,
    manifest: &Manifest,
) -> eyre::Result<Vec<u8>> {
    let plain = serde_json::to_vec(manifest)?;
    let mut out = MANIFEST_MAGIC.to_vec();
    out.extend(manifest_sealer(cluster_key).seal(&manifest_aad(&manifest.app, name), &plain)?);
    Ok(out)
}

/// Why a backup is not restored.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("the backup directory holds no backup {0}")]
    NotFound(String),
    #[error("{0}")]
    Bad(String),
    #[error(
        "{subject}/ does not say which backup is the newest: {latest} was written last, but \
         {highest} is at a higher log index. One of them is from before the cluster was founded \
         again, or from a node that was behind. Move the one not wanted out \
         of the directory, or name the backup of an app to restore"
    )]
    Unclear {
        subject: String,
        latest: String,
        highest: String,
    },
    #[error("{}", unknown_format(file, *format, merod))]
    UnknownFormat {
        file: String,
        format: u32,
        merod: String,
    },
    #[error(
        "{file} was written by merod {backup}, newer than this node's {own}: a release \
         does not restore what a newer one wrote; restore it on {backup} or newer"
    )]
    NewerRelease {
        file: String,
        backup: String,
        own: String,
    },
}

impl BackupError {
    /// The API's error code for it.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "BACKUP_NOT_FOUND",
            Self::Bad(_) | Self::Unclear { .. } => "BAD_BACKUP",
            Self::UnknownFormat { .. } => "UNKNOWN_BACKUP_FORMAT",
            Self::NewerRelease { .. } => "BACKUP_FROM_NEWER_RELEASE",
        }
    }
}

/// Why `file` (`{subject}/{name}`) is not restored, and what to do instead.
fn unknown_format(file: &str, format: u32, merod: &str) -> String {
    if format != COPY_FORMAT {
        return format!(
            "{file} was written in backup format {format} (by merod {merod}), which this release \
             does not read (formats 0 to {FORMAT}); restore it on that release or a newer one"
        );
    }
    let app = file.split('/').next().unwrap_or_default();
    format!(
        "{file} is a full copy, which is restored together with the packs of the app's log: build \
         the state of a minute with `ops build {app} --minute <time>` on a node whose --backup-dir \
         or --restore-from holds the copy and pieces/, then `ops restore {app} --built <name>` there; or name a \
         whole state with --backup"
    )
}

/// `why` the backup file `file` (`{subject}/{name}`) is not good.
pub(super) fn bad(file: &str, why: impl std::fmt::Display) -> BackupError {
    BackupError::Bad(format!("{file}: {why}"))
}

/// Refuses `file`, which merod `backup` wrote, when that is newer than `own`.
pub(super) fn check_release(file: &str, backup: &str, own: &str) -> Result<(), BackupError> {
    let versions = semver::Version::parse(backup).ok();
    let newer = match versions.zip(semver::Version::parse(own).ok()) {
        // Build metadata orders nothing: `1.0.0+rc.48` is `1.0.0`.
        Some((backup, own)) => backup.cmp_precedence(&own).is_gt(),
        None => backup != own,
    };
    if newer {
        return Err(BackupError::NewerRelease {
            file: file.to_owned(),
            backup: backup.to_owned(),
            own: own.to_owned(),
        });
    }
    Ok(())
}

/// The index, group and snapshot id a backup file's name says ([`file_name`]'s form, no path);
/// `None`: `name` is no backup file's.
pub(super) fn parse_name(name: &str) -> Option<(u64, u64, &str)> {
    let plain = name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_');
    let mut parts = name.strip_suffix(".snap")?.splitn(3, '.');
    let (index, group, id) = (parts.next()?, parts.next()?, parts.next()?);
    if !plain || index.len() != 20 {
        return None;
    }
    Some((index.parse().ok()?, group.parse().ok()?, id))
}

pub(super) fn manifest_path(app_dir: &Path, name: &str) -> PathBuf {
    app_dir.join(format!("{name}{MANIFEST_SUFFIX}"))
}

/// The manifest of `app_id`'s backup file `name` in `app_dir`, which must name that file
/// (`None`: it has none). The system group's may be a full copy's, told as one of a snapshot file.
pub(crate) fn read_manifest(
    app_dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
) -> Result<Option<Manifest>, BackupError> {
    let file = format!("{app_id}/{name}");
    let bytes = match read_at_most(&manifest_path(app_dir, name), MAX_MANIFEST_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(bad(&file, "its manifest is too large")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(bad(&file, format_args!("its manifest does not read: {e}"))),
    };
    let m = match open_manifest(cluster_key, app_id, name, &bytes) {
        Err(BackupError::UnknownFormat { format, merod, .. })
            if app_id == SYSTEM && format == COPY_FORMAT =>
        {
            let copy = super::copy::open_manifest(cluster_key, app_id, name, &bytes, None);
            if copy.is_err() {
                // Not damaged: a later release may say more in it.
                check_release(&file, &merod, crate::RELEASE_VERSION)?;
            }
            return Ok(copy?.map(|m| m.of_backup(name)));
        }
        opened => opened?,
    };
    if m.app != app_id || parse_name(name) != Some((m.index, m.group, m.snapshot_id.as_str())) {
        return Err(not_the_one(&file));
    }
    Ok(Some(m))
}

pub(super) fn not_the_one(file: &str) -> BackupError {
    bad(file, "the file is not the one its manifest names")
}

/// Open a manifest sealed for `app_id`'s backup file `name`.
///
/// # Errors
/// It does not open under this cluster's key for that app and name, or names a
/// format this release does not read.
pub fn open_manifest(
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
    bytes: &[u8],
) -> Result<Manifest, BackupError> {
    let plain = open_plain(cluster_key, app_id, name, bytes, FORMAT)?;
    serde_json::from_slice(&plain).map_err(|e| bad(&format!("{app_id}/{name}"), e))
}

/// The bytes of the manifest `name` of `app_id`, if it is of a format up to `reads`.
pub(super) fn open_plain(
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
    bytes: &[u8],
    reads: u32,
) -> Result<Vec<u8>, BackupError> {
    let file = format!("{app_id}/{name}");
    let plain = open_sealed(cluster_key, app_id, name, bytes)?;
    let head: ManifestHead = serde_json::from_slice(&plain).map_err(|e| bad(&file, e))?;
    if head.format > reads {
        return Err(BackupError::UnknownFormat {
            file,
            format: head.format,
            merod: head.merod,
        });
    }
    Ok(plain)
}

/// What was sealed beside a backup of `app_id` as `name`.
pub(super) fn open_sealed(
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
    bytes: &[u8],
) -> Result<Vec<u8>, BackupError> {
    let file = format!("{app_id}/{name}");
    let sealed = bytes
        .strip_prefix(MANIFEST_MAGIC)
        .ok_or_else(|| bad(&file, "its manifest is not one"))?;
    manifest_sealer(cluster_key)
        .open(&manifest_aad(app_id, name), sealed)
        .map_err(|_| {
            bad(
                &file,
                "its manifest does not open: another cluster wrote it, or it belongs to another \
                 app or file",
            )
        })
}

/// The snapshot id an app's backup carries for the live snapshot `id`: the backup is that
/// snapshot written again without the run scopes (`write`), which frames bind to the id.
#[must_use]
pub fn stored_id(app: &str, id: &str) -> String {
    if app == SYSTEM {
        id.to_owned()
    } else {
        format!("{id}-k")
    }
}

/// What the snapshot id of a state that nothing proves ends with, so that its name says it to
/// whoever signs a restore of it.
pub(super) const UNPROVEN: &str = "-unproven";

/// [`stored_id`] of a state that nothing proves.
#[must_use]
pub fn unproven_id(app: &str, id: &str) -> String {
    format!("{}{UNPROVEN}", stored_id(app, id))
}
