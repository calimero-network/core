//! Encrypted app snapshots in object storage (a directory stands in for a
//! bucket), and the keys the cluster derives per app from its cluster key K_c
//! (`crate::cluster_key`).
//!
//! A backup is the app group's Raft snapshot file as the log wrote it, sealed
//! frame by frame under K_c, beside its manifest ([`Manifest`]): which app,
//! group and index it holds, the file's SHA-256, and the release and backup
//! format that wrote it, sealed under a key derived from K_c and bound to the
//! app and the file name. So a backup opens, and restores, only on a node that
//! holds this cluster's K_c, and a file moved under another app's name or
//! swapped for another is refused ([`find`]).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use calimero_log::store::Sealer;
use ring::hmac;
use serde::{Deserialize, Serialize};

/// The app's TEE key: what values sealed to the app's TEE (`TeeSecret`, an
/// `#[app::tee]` run's own state) open with. The cluster is the app's TEE, so
/// every node derives the same key from K_c, and nothing outside it can.
#[must_use]
pub fn tee_key(cluster_key: &[u8; 32], app_id: &str) -> [u8; 32] {
    tag(cluster_key, format!("calimero.tee.v1|{app_id}"))
}

/// The key that stands for `account`'s devices in `app`: a member's share is
/// sealed to it, not to each device; the member reads through the node,
/// which opens it only in that member's own runs.
#[must_use]
pub fn member_key(cluster_key: &[u8; 32], app_id: &str, account: &str) -> [u8; 32] {
    tag(
        cluster_key,
        format!("calimero.member.v1|{app_id}|{account}"),
    )
}

/// The key the app's files are wrapped and its compute runs are derived under:
/// separate from the TEE key, which is also a curve private key.
#[must_use]
pub fn file_key(cluster_key: &[u8; 32], app_id: &str) -> [u8; 32] {
    tag(cluster_key, format!("calimero.files.v1|{app_id}"))
}

/// The key `crypto.sign` and `crypto.verify` use: the app's, so another app or cluster's tags fail.
#[must_use]
pub fn app_mac_key(cluster_key: &[u8; 32], app_id: &str) -> [u8; 32] {
    tag(cluster_key, format!("calimero.app-mac.v1|{app_id}"))
}

/// The cluster's identity: an Ed25519 key only a node holding the cluster key can make, so its
/// signature proves a node of this cluster signed. Its public half names the cluster to job nodes.
#[must_use]
pub fn cluster_identity_key(cluster_key: &[u8; 32]) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&tag(cluster_key, "calimero.cluster-identity.v1"))
}

/// `HMAC-SHA256(key, label)`: every key this node derives from another is one.
pub(crate) fn tag(key: &[u8; 32], label: impl AsRef<[u8]>) -> [u8; 32] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), label.as_ref());
    let mut out = [0; 32];
    out.copy_from_slice(&tag.as_ref()[..32]);
    out
}

/// A backup's file name: the index it is at, the app's group, the snapshot.
#[must_use]
pub fn file_name(index: u64, group: u64, snapshot_id: &str) -> String {
    format!("{index:020}.{group}.{snapshot_id}.snap")
}

/// What a backup did with each group it listed (`Node::backup`, `POST /ops/backup`'s
/// answer): nothing a backup leaves out is silent
/// ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupReport {
    /// How many snapshots it wrote (a snapshot the directory holds already is not written again).
    pub written: usize,
    /// The subjects (an app id, [`SYSTEM`], a session or tenant subject) whose backup the
    /// directory now holds, written now or before.
    pub backed_up: Vec<String>,
    /// The subjects of the groups the node stopped holding while the backup ran, so it
    /// backed up none of them.
    pub skipped: Vec<String>,
    /// The groups whose backup is behind what the node applied: the snapshot asked for did
    /// not come in time, so the one before it was taken (or none was there).
    pub behind: Vec<BehindGroup>,
}

/// A group [`BackupReport::behind`] names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BehindGroup {
    /// Its subject, as [`BackupReport::backed_up`] names it.
    pub subject: String,
    /// The index of the snapshot backed up; `None`: the group had no snapshot to back up.
    pub index: Option<u64>,
    /// What the node had applied when the backup asked for a fresh snapshot.
    pub applied: u64,
}

/// The copy of K_c a backup directory keeps for a release, as the last backup pass found it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyCopy {
    pub release: String,
    /// When the file was written, Unix seconds (`None`: there is none).
    pub written_at: Option<u64>,
    /// Whether it opened with this node's K_r, to this cluster's K_c.
    pub good: bool,
}

/// The newest backup of a group, as the last backup pass found it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupBackup {
    /// The log index it is at (`None`: the group has no backup).
    pub index: Option<u64>,
    /// When its manifest says it was written, Unix seconds (`None`: it is not good).
    pub written_at: Option<u64>,
    /// Whether it, its manifest and the cluster key's copy all opened.
    pub good: bool,
}

/// What a backup pass found in the directory once it had written there
/// ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).
#[derive(Clone, Debug)]
pub struct Checked {
    /// When the pass ended, Unix seconds.
    pub at: u64,
    pub key_copy: KeyCopy,
    /// By subject, each group the pass backed up or failed to.
    pub(crate) groups: BTreeMap<String, CheckedGroup>,
}

/// A group's newest backup, judged without the cluster key's copy.
#[derive(Clone, Debug, Default)]
pub(crate) struct CheckedGroup {
    found: GroupBackup,
    /// The files it was read from, when it opened: unchanged, they are not read again.
    files: Option<[FileStamp; 2]>,
}

/// A file as its directory lists it: path, size and modification time.
type FileStamp = (PathBuf, u64, std::time::SystemTime);

impl Checked {
    /// `subject`'s newest backup: good only while the cluster key's copy is.
    #[must_use]
    pub fn group(&self, subject: &str) -> Option<GroupBackup> {
        self.groups.get(subject).map(|g| self.judged(g))
    }

    /// How many groups the pass covered, and how many have a good newest backup.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        let good = self.groups.values().filter(|g| self.judged(g).good);
        (self.groups.len(), good.count())
    }

    fn judged(&self, group: &CheckedGroup) -> GroupBackup {
        GroupBackup {
            good: group.found.good && self.key_copy.good,
            ..group.found.clone()
        }
    }
}

/// The subject of the system group's backups: `{backup-dir}/system/`, where
/// an app's id would be. No app id is this word.
pub const SYSTEM: &str = "system";

/// The subject of organization `org`'s tenant group's backup, beside the
/// system backup: what root's mirror does not hold (its pending invites, the
/// proofs it used) comes back from it.
#[must_use]
pub fn tenant_subject(org: &str) -> String {
    format!("tenant-{org}")
}

/// The subject of session group `k`'s backup, beside the system backup.
#[must_use]
pub fn session_subject(k: u32) -> String {
    format!("session-{k}")
}

/// Where the cluster key K_c is kept in a backup directory: one file per
/// mero-tee release, K_c wrapped under that release's K_r
/// ([`crate::cluster_key::wrap`]). A node of that release and cluster name,
/// attested by that release's mero-kms, unwraps it, so a cluster can be
/// founded again on its own K_c ([`cluster_key_from`]); nothing else can.
pub const KEYS: &str = "cluster-key";

/// Where code is kept in a backup directory: every bundle and package the
/// system state names, by hash, sealed under `code_sealer`'s key.
pub const CODE: &str = "code";

/// A kept cluster key file is never larger: magic, nonce, the key and a tag.
pub const MAX_KEY_FILE_BYTES: u64 = 4096;

/// A kept code file is never larger: the largest blob, sealed.
pub const MAX_CODE_FILE_BYTES: u64 = crate::node::MAX_BLOB_BYTES as u64 + 64;

/// The key code in a backup directory is sealed under: a bundle a raw upload
/// made may be private to its owner.
fn code_sealer(cluster_key: &[u8; 32]) -> Sealer {
    Sealer::new(&tag(cluster_key, "calimero.backup.code.v1"))
}

/// Whether `name` can name a file in a backup directory's key or code
/// directory: no path.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_' || b == b'+')
}

/// Keep K_c in `dir` wrapped under `storage_key`, the K_r of `release`, once
/// per release, and open the copy kept. Answers whether it wrote one.
///
/// # Errors
/// The copy does not open to `cluster_key`. It is left as it is: it may be another cluster's
/// only copy.
pub fn keep_cluster_key(
    dir: &Path,
    release: &str,
    storage_key: &[u8; 32],
    cluster_key: &[u8; 32],
) -> eyre::Result<bool> {
    if !plain_name(release) {
        eyre::bail!("release {release:?} cannot name a file");
    }
    let path = dir.join(KEYS);
    let file = path.join(release);
    let missing = !file.exists();
    if missing {
        #[cfg(feature = "testing")]
        crate::testing::backup_file_write(dir);
        crate::cluster_key::write_secret(
            &path,
            release,
            &crate::cluster_key::wrap(storage_key, cluster_key)?,
        )?;
    }
    if std::fs::metadata(&file)?.len() > MAX_KEY_FILE_BYTES
        || crate::cluster_key::unwrap(storage_key, &std::fs::read(&file)?).ok()
            != Some(*cluster_key)
    {
        eyre::bail!(
            "{} does not open to this cluster's key with this node's storage key; move it away \
             and the next backup writes a new copy",
            file.display()
        );
    }
    Ok(missing)
}

/// When `dir`'s copy of K_c for `release` was written, Unix seconds.
#[must_use]
pub fn key_copy_written_at(dir: &Path, release: &str) -> Option<u64> {
    let written = std::fs::metadata(dir.join(KEYS).join(release))
        .and_then(|m| m.modified())
        .ok()?;
    let since = written.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_secs())
}

/// The cluster key K_c a backup directory keeps, unwrapped with this node's
/// K_r: the copy one of the cluster's nodes on this node's release wrote.
///
/// # Errors
/// No copy opens with this K_r: the cluster name or the release differs from
/// every node that wrote one.
pub fn cluster_key_from(dir: &Path, storage_key: &[u8; 32]) -> eyre::Result<[u8; 32]> {
    let path = dir.join(KEYS);
    let mut releases = Vec::new();
    for entry in std::fs::read_dir(&path)
        .map_err(|e| eyre::eyre!("{} holds no cluster key: {e}", path.display()))?
    {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !plain_name(&name) || entry.metadata()?.len() > MAX_KEY_FILE_BYTES {
            continue;
        }
        if let Ok(key) = crate::cluster_key::unwrap(storage_key, &std::fs::read(entry.path())?) {
            return Ok(key);
        }
        releases.push(name);
    }
    releases.sort();
    eyre::bail!(
        "no cluster key in {} opens with this node's storage key: it holds copies for releases \
         {releases:?}. Found the cluster again on one of those releases, under the same cluster \
         name, while its mero-kms still serves; then upgrade it as usual",
        path.display()
    )
}

/// Keep `bytes`, code named by its SHA-256 `hash`, in `dir`. Answers whether
/// it wrote it.
pub fn keep_code(
    dir: &Path,
    cluster_key: &[u8; 32],
    hash: &str,
    bytes: &[u8],
) -> eyre::Result<bool> {
    if !plain_name(hash) {
        eyre::bail!("{hash:?} cannot name a file");
    }
    let path = dir.join(CODE);
    if path.join(hash).exists() {
        return Ok(false);
    }
    #[cfg(feature = "testing")]
    crate::testing::backup_file_write(dir);
    std::fs::create_dir_all(&path)?;
    let tmp = path.join(format!(".{hash}.tmp"));
    std::fs::write(&tmp, code_sealer(cluster_key).seal(hash.as_bytes(), bytes)?)?;
    std::fs::File::open(&tmp)?.sync_all()?;
    std::fs::rename(&tmp, path.join(hash))?;
    sync_dir(&path)?;
    Ok(true)
}

/// Make the names in `dir` (a file renamed or written into it) durable: a
/// rename reaches the disk with the directory, not with the file.
fn sync_dir(dir: &Path) -> eyre::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// The code a backup directory keeps: `(hash, bytes)` for every file that
/// opens under this cluster's key and whose bytes hash to its name.
pub fn code(dir: &Path, cluster_key: &[u8; 32]) -> eyre::Result<Vec<(String, Vec<u8>)>> {
    let path = dir.join(CODE);
    let Ok(entries) = std::fs::read_dir(&path) else {
        return Ok(Vec::new());
    };
    let sealer = code_sealer(cluster_key);
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let hash = entry.file_name().to_string_lossy().into_owned();
        if !plain_name(&hash) || entry.metadata()?.len() > MAX_CODE_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = sealer.open(hash.as_bytes(), &std::fs::read(entry.path())?) else {
            continue;
        };
        if hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes)) == hash {
            out.push((hash, bytes));
        }
    }
    Ok(out)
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
    let path = dir.join(app_id);
    if !path.exists() {
        return Ok(None);
    }
    let mut files: Vec<_> = std::fs::read_dir(&path)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "snap"))
        .collect();
    files.sort();
    let Some(file) = files.pop() else {
        return Ok(None);
    };
    let name = file
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| eyre::eyre!("bad backup name {}", file.display()))?;
    let mut parts = name.splitn(3, '.');
    let (Some(index), Some(group), Some(id)) = (parts.next(), parts.next(), parts.next()) else {
        eyre::bail!("bad backup name {name}");
    };
    let mut rows = Vec::new();
    calimero_log::read_snapshot_file(cluster_key, group.parse()?, id, &file, |k, v| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(())
    })?;
    Ok(Some((index.parse()?, rows)))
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

const MANIFEST_MAGIC: &[u8] = b"calimero.backup-manifest.v1\n";
const MANIFEST_LABEL: &str = "calimero.backup.manifest.v1";

/// What a backup records about itself (sealed beside the snapshot file as
/// `{name}.manifest`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    /// The backup format ([`FORMAT`]); a release reads the formats up to its own.
    pub format: u32,
    /// The `merod` version that wrote it: a node of an older version does not
    /// restore it ([`Found::check_release`]).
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
struct ManifestHead {
    format: u32,
    #[serde(default)]
    merod: String,
}

fn manifest_sealer(cluster_key: &[u8; 32]) -> Sealer {
    Sealer::new(&tag(cluster_key, MANIFEST_LABEL))
}

fn manifest_aad(app: &str, name: &str) -> Vec<u8> {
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
    #[error("no backup of this app named {0} in the backup directory")]
    NotFound(String),
    #[error("{0}")]
    Bad(String),
    #[error(
        "this backup was written in backup format {format} (by merod {merod}), which this \
         release does not read (formats 0 to {FORMAT}); restore it on that release or a newer one"
    )]
    UnknownFormat { format: u32, merod: String },
    #[error(
        "this backup was written by merod {backup}, newer than this node's {own}: a release \
         does not restore what a newer one wrote; restore it on {backup} or newer"
    )]
    NewerRelease { backup: String, own: String },
}

impl BackupError {
    /// The API's error code for it.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "BACKUP_NOT_FOUND",
            Self::Bad(_) => "BAD_BACKUP",
            Self::UnknownFormat { .. } => "UNKNOWN_BACKUP_FORMAT",
            Self::NewerRelease { .. } => "BACKUP_FROM_NEWER_RELEASE",
        }
    }
}

fn bad(e: impl std::fmt::Display) -> BackupError {
    BackupError::Bad(e.to_string())
}

/// A backup file found, checked against its manifest.
#[derive(Clone, Debug)]
pub struct Found {
    pub path: PathBuf,
    /// The snapshot file's name in the app's backup directory.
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

    /// Refuse a backup a newer `merod` than `own` wrote: its state may hold
    /// what this release does not know, and would drop.
    ///
    /// # Errors
    /// [`BackupError::NewerRelease`].
    pub fn check_release(&self, own: &str) -> Result<(), BackupError> {
        let Some(m) = &self.manifest else {
            return Ok(());
        };
        let newer = match (
            semver::Version::parse(&m.merod),
            semver::Version::parse(own),
        ) {
            (Ok(backup), Ok(own)) => backup > own,
            _ => m.merod != own,
        };
        if newer {
            return Err(BackupError::NewerRelease {
                backup: m.merod.clone(),
                own: own.to_owned(),
            });
        }
        Ok(())
    }
}

/// Whether `name` can be a backup file's name: no path, the snapshot form.
fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME_LEN
        && name.ends_with(".snap")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
        && !name.starts_with('.')
}

/// SHA-256 of a file, hex, read in pieces.
pub fn file_sha256(path: &Path) -> eyre::Result<String> {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0_u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex::encode(ctx.finish()))
}

/// The newest backup file in `app_dir` that `wanted` takes, by its name.
fn newest_name(app_dir: &Path, wanted: impl Fn(&str) -> bool) -> Option<String> {
    std::fs::read_dir(app_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| valid_name(n) && wanted(n))
        .max()
}

/// The newest backup of `subject`, for founding a cluster again: only one whose manifest says
/// which index it is at, since nothing seals a file name.
///
/// # Errors
/// As [`find`], and a newest backup without a manifest.
pub fn find_for_founding(
    dir: &Path,
    cluster_key: &[u8; 32],
    subject: &str,
) -> Result<Found, BackupError> {
    let found = find(dir, cluster_key, subject, None)?;
    if found.manifest.is_none() {
        return Err(BackupError::Bad(format!(
            "the newest backup in {subject}/, {}, has no manifest, so nothing proves which index \
             it is at; copy its {MANIFEST_SUFFIX} file beside it, or move it out of the directory",
            found.name
        )));
    }
    Ok(found)
}

/// Check the newest backup of `subject`'s group `group` in `dir`: its manifest opens and names
/// the file, and every frame of the file opens. `last`, what the pass before found, stands while
/// the files are the ones it read.
pub(crate) fn check_newest(
    dir: &Path,
    cluster_key: &[u8; 32],
    subject: &str,
    group: u64,
    last: Option<&CheckedGroup>,
) -> CheckedGroup {
    let at = dir.join(subject);
    // An app restored earlier left backups of its old group beside this one's.
    let of_group = |name: &str| name.split('.').nth(1).and_then(|g| g.parse().ok()) == Some(group);
    let Some(name) = newest_name(&at, of_group) else {
        return CheckedGroup::default();
    };
    let files = stamp(at.join(&name)).zip(stamp(at.join(format!("{name}{MANIFEST_SUFFIX}"))));
    let files = files.map(|(snapshot, manifest)| [snapshot, manifest]);
    if let Some(last) = last.filter(|l| l.files.is_some() && l.files == files) {
        return last.clone();
    }
    let written_at = find(dir, cluster_key, subject, Some(&name))
        .ok()
        .and_then(|f| {
            calimero_log::read_snapshot_file(
                cluster_key,
                group,
                &f.snapshot_id,
                &f.path,
                |_, _| Ok(()),
            )
            .ok()?;
            f.manifest.map(|m| m.written_at)
        });
    CheckedGroup {
        found: GroupBackup {
            index: name.split('.').next().and_then(|i| i.parse().ok()),
            written_at,
            good: written_at.is_some(),
        },
        files: files.filter(|_| written_at.is_some()),
    }
}

fn stamp(path: PathBuf) -> Option<FileStamp> {
    let m = std::fs::metadata(&path).ok()?;
    Some((path, m.len(), m.modified().ok()?))
}

/// Find the backup `name` of `app_id` under `dir` (the newest when `None`),
/// and check it against its manifest: the manifest opens under this cluster's
/// key for this app and file name, its format is one this release reads, and
/// it names the file's index, group, snapshot and SHA-256. A file without a
/// manifest is format 0, judged by its name alone (the caller checks that its
/// group is the app's; a founding takes none, [`find_for_founding`]).
///
/// # Errors
/// No such backup, a manifest that does not open or match, or an unknown format.
pub fn find(
    dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    name: Option<&str>,
) -> Result<Found, BackupError> {
    let app_dir = dir.join(app_id);
    let name = match name {
        Some(n) if !valid_name(n) => {
            return Err(BackupError::Bad(format!("{n:?} is not a backup file name")))
        }
        Some(n) => n.to_owned(),
        None => {
            newest_name(&app_dir, |_| true).ok_or_else(|| BackupError::NotFound("(any)".into()))?
        }
    };
    let path = app_dir.join(&name);
    if !path.is_file() {
        return Err(BackupError::NotFound(name));
    }
    let stem = name.trim_end_matches(".snap");
    let mut parts = stem.splitn(3, '.');
    let (Some(index), Some(group), Some(snapshot_id)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(BackupError::Bad(format!(
            "{name:?} is not a backup file name"
        )));
    };
    let index: u64 = index.parse().map_err(bad)?;
    let group: u64 = group.parse().map_err(bad)?;
    let sha256 = file_sha256(&path).map_err(bad)?;
    let manifest_path = app_dir.join(format!("{name}{MANIFEST_SUFFIX}"));
    if std::fs::metadata(&manifest_path).is_ok_and(|m| m.len() > MAX_MANIFEST_BYTES) {
        return Err(BackupError::Bad(
            "the backup's manifest is too large".into(),
        ));
    }
    let manifest = match std::fs::read(&manifest_path) {
        Ok(bytes) => Some(open_manifest(cluster_key, app_id, &name, &bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(bad(e)),
    };
    if let Some(m) = &manifest {
        let matches = m.app == app_id
            && m.index == index
            && m.group == group
            && m.snapshot_id == snapshot_id
            && m.sha256 == sha256;
        if !matches {
            return Err(BackupError::Bad(
                "the backup file is not the one its manifest names".into(),
            ));
        }
    }
    let snapshot_id = snapshot_id.to_owned();
    Ok(Found {
        path,
        name,
        index,
        group,
        snapshot_id,
        sha256,
        manifest,
    })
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
    let sealed = bytes
        .strip_prefix(MANIFEST_MAGIC)
        .ok_or_else(|| BackupError::Bad("not a backup manifest".into()))?;
    let plain = manifest_sealer(cluster_key)
        .open(&manifest_aad(app_id, name), sealed)
        .map_err(|_| {
            BackupError::Bad(
                "the backup's manifest does not open: another cluster wrote it, or it belongs \
                 to another app or file"
                    .into(),
            )
        })?;
    let head: ManifestHead = serde_json::from_slice(&plain).map_err(bad)?;
    if head.format > FORMAT {
        return Err(BackupError::UnknownFormat {
            format: head.format,
            merod: head.merod,
        });
    }
    serde_json::from_slice(&plain).map_err(bad)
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

/// Copy the snapshot file `snapshot` of `manifest.app` into `dir` as a backup, with its manifest
/// beside it.
/// Answers whether it wrote one (`false`: that backup is there already).
pub fn write(
    dir: &Path,
    cluster_key: &[u8; 32],
    snapshot: &Path,
    manifest: &Manifest,
) -> eyre::Result<bool> {
    let path = dir.join(&manifest.app);
    std::fs::create_dir_all(&path)?;
    let live_id = manifest.snapshot_id.clone();
    let mut manifest = manifest.clone();
    manifest.snapshot_id = stored_id(&manifest.app, &live_id);
    let name = file_name(manifest.index, manifest.group, &manifest.snapshot_id);
    let out = path.join(&name);
    if out.exists() {
        return Ok(false);
    }
    // The manifest first, the file it names last: a backup is listed only
    // once both are there.
    // Each on the disk before the rename names it: a crash then never leaves a
    // backup listed whose file or manifest is empty or short.
    let tmp = path.join(format!(".{name}.tmp"));
    if manifest.app == SYSTEM {
        let _bytes = std::fs::copy(snapshot, &tmp)?;
    } else {
        calimero_log::filter_snapshot_file(
            cluster_key,
            manifest.group,
            &live_id,
            snapshot,
            &manifest.snapshot_id,
            &tmp,
            |_| false,
        )?;
    }
    // Held here, once the copy is written: two backups of one snapshot meet
    // on the same temporary file.
    #[cfg(feature = "testing")]
    crate::testing::backup_file_write(dir);
    std::fs::File::open(&tmp)?.sync_all()?;
    manifest.sha256 = file_sha256(&tmp)?;
    let manifest_path = path.join(format!("{name}{MANIFEST_SUFFIX}"));
    std::fs::write(
        &manifest_path,
        seal_manifest(cluster_key, &name, &manifest)?,
    )?;
    std::fs::File::open(&manifest_path)?.sync_all()?;
    std::fs::rename(&tmp, &out)?;
    sync_dir(&path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_mac_key_is_fixed_and_differs_per_app_and_cluster() {
        let key = app_mac_key(&[9; 32], "app-a");
        assert_eq!(
            hex::encode(key),
            "f13458f8e3984d911a3fca52501c1e83c7fa9c3d36568ed2394de6ef83b579d3"
        );
        assert_ne!(key, app_mac_key(&[9; 32], "app-b"));
        assert_ne!(key, app_mac_key(&[8; 32], "app-a"));
    }

    fn manifest(app: &str, name: &str) -> Manifest {
        let stem = name.trim_end_matches(".snap");
        let parts: Vec<&str> = stem.splitn(3, '.').collect();
        Manifest {
            format: FORMAT,
            merod: "1.0.0".into(),
            release: "1.0.0".into(),
            app: app.into(),
            group: parts[1].parse().unwrap(),
            index: parts[0].parse().unwrap(),
            snapshot_id: parts[2].into(),
            sha256: String::new(),
            written_at: 0,
            node: 1,
        }
    }

    /// The rows of a snapshot of group 3: one plain row.
    fn plain_rows() -> Vec<(Vec<u8>, Vec<u8>)> {
        vec![(b"h".to_vec(), b"head".to_vec())]
    }

    /// A backup directory holding `app`'s snapshot `name` of `rows`, written as `write` writes it.
    fn backed_up_rows(
        key: &[u8; 32],
        app: &str,
        name: &str,
        rows: &[(Vec<u8>, Vec<u8>)],
    ) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let snap = dir.path().join("source.snap");
        let m = manifest(app, name);
        calimero_log::write_snapshot_file(key, m.group, &m.snapshot_id, &snap, rows).unwrap();
        assert!(write(dir.path(), key, &snap, &m).unwrap());
        assert!(!write(dir.path(), key, &snap, &m).unwrap());
        dir
    }

    fn backed_up(key: &[u8; 32], app: &str, name: &str) -> tempfile::TempDir {
        backed_up_rows(key, app, name, &plain_rows())
    }

    /// The name an app's backup of the snapshot `name` is stored under.
    fn stored_name(app: &str, name: &str) -> String {
        let m = manifest(app, name);
        file_name(m.index, m.group, &stored_id(app, &m.snapshot_id))
    }

    #[test]
    fn a_backup_is_found_with_its_manifest_and_only_under_its_own_name() {
        let key = [7; 32];
        let name = stored_name("app", &file_name(42, 3, "42-1-abc"));
        let dir = backed_up(&key, "app", &file_name(42, 3, "42-1-abc"));
        let found = find(dir.path(), &key, "app", None).unwrap();
        assert_eq!((found.index, found.group), (42, 3));
        assert_eq!(found.snapshot_id, "42-1-abc-k");
        assert_eq!(found.format(), FORMAT);
        assert_eq!(
            find(dir.path(), &key, "app", Some(&name)).unwrap().name,
            name
        );

        // Another cluster's key opens no manifest.
        let e = find(dir.path(), &[8; 32], "app", None).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        // Moved under another app, it is refused.
        std::fs::rename(dir.path().join("app"), dir.path().join("other")).unwrap();
        let e = find(dir.path(), &key, "other", None).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        std::fs::rename(dir.path().join("other"), dir.path().join("app")).unwrap();
        // Another file under its name is refused.
        std::fs::write(dir.path().join("app").join(&name), b"swapped").unwrap();
        let e = find(dir.path(), &key, "app", None).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        // Names are file names only.
        for bad_name in ["../app/x.snap", "x", ".hidden.snap"] {
            let e = find(dir.path(), &key, "app", Some(bad_name)).unwrap_err();
            assert_eq!(e.code(), "BAD_BACKUP", "{bad_name}: {e}");
        }
        let e = find(
            dir.path(),
            &key,
            "app",
            Some("00000000000000000001.3.x.snap"),
        )
        .unwrap_err();
        assert_eq!(e.code(), "BACKUP_NOT_FOUND", "{e}");
    }

    #[test]
    fn a_system_backup_is_copied_as_it_is() {
        let key = [7; 32];
        let name = file_name(4, 1, "4-1-abc");
        let dir = tempfile::tempdir().unwrap();
        let snap = dir.path().join("source.snap");
        std::fs::write(&snap, b"frames").unwrap();
        assert!(write(dir.path(), &key, &snap, &manifest(SYSTEM, &name)).unwrap());
        let found = find(dir.path(), &key, SYSTEM, None).unwrap();
        assert_eq!(found.snapshot_id, "4-1-abc");
        assert_eq!(std::fs::read(&found.path).unwrap(), b"frames");
    }

    #[test]
    fn a_backup_without_a_manifest_is_format_0() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app")).unwrap();
        let name = file_name(5, 2, "5-1-abc");
        std::fs::write(dir.path().join("app").join(&name), b"frames").unwrap();
        let found = find(dir.path(), &[7; 32], "app", None).unwrap();
        assert_eq!(found.format(), 0);
        assert!(found.manifest.is_none());
        found.check_release("0.0.1").unwrap();
    }

    #[test]
    fn founding_takes_no_backup_without_a_manifest() {
        let key = [7; 32];
        let name = file_name(4, 1, "4-1-abc");
        let dir = backed_up(&key, SYSTEM, &name);
        assert_eq!(
            find_for_founding(dir.path(), &key, SYSTEM).unwrap().index,
            4
        );
        std::fs::remove_file(dir.path().join(SYSTEM).join(format!("{name}.manifest"))).unwrap();
        let e = find_for_founding(dir.path(), &key, SYSTEM).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        assert!(e.to_string().contains(&name), "{e}");
    }

    #[test]
    fn the_newest_backup_of_a_group_is_good_only_while_it_opens() {
        let key = [7; 32];
        let name = file_name(9, 3, "9-1-abc");
        let dir = backed_up(&key, "app", &name);
        let at = dir.path().join("app");
        // Of the group the app was in before a restore, at a later index.
        std::fs::write(at.join(file_name(50, 2, "50-1-old")), b"old").unwrap();
        let check = |last: Option<&CheckedGroup>| check_newest(dir.path(), &key, "app", 3, last);
        let good = check(None);
        let expect = |written_at, good| GroupBackup {
            index: Some(9),
            written_at,
            good,
        };
        assert_eq!(good.found, expect(Some(0), true));
        assert_eq!(check(Some(&good)).found, good.found);

        // Damaged since: the last pass's answer does not stand.
        let file = at.join(stored_name("app", &name));
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(check(Some(&good)).found, expect(None, false));

        // A manifest that names the file as it is does not make frames that do not open good.
        let mut m = manifest("app", &stored_name("app", &name));
        m.sha256 = file_sha256(&file).unwrap();
        let sealed = seal_manifest(&key, &stored_name("app", &name), &m).unwrap();
        let manifest_file = at.join(format!("{}.manifest", stored_name("app", &name)));
        std::fs::write(&manifest_file, sealed).unwrap();
        assert_eq!(check(None).found, expect(None, false));

        // Whole again, but with no manifest.
        std::fs::write(&file, &bytes).unwrap();
        std::fs::remove_file(&manifest_file).unwrap();
        assert_eq!(check(None).found, expect(None, false));

        assert_eq!(
            check_newest(dir.path(), &key, "app", 4, None).found,
            GroupBackup::default(),
            "no backup of the group"
        );
    }

    #[test]
    fn a_newer_release_or_format_is_refused_clearly() {
        let key = [7; 32];
        let name = file_name(1, 2, "1-1-abc");
        let dir = backed_up(&key, "app", &name);
        let found = find(dir.path(), &key, "app", None).unwrap();
        found.check_release("1.0.0").unwrap();
        found.check_release("1.2.0").unwrap();
        let e = found.check_release("1.0.0-rc.15").unwrap_err();
        assert_eq!(e.code(), "BACKUP_FROM_NEWER_RELEASE", "{e}");
        assert!(e.to_string().contains("1.0.0"), "{e}");

        let mut future = manifest("app", &name);
        future.format = FORMAT + 1;
        future.merod = "9.0.0".into();
        let sealed = seal_manifest(&key, &name, &future).unwrap();
        let e = open_manifest(&key, "app", &name, &sealed).unwrap_err();
        assert_eq!(e.code(), "UNKNOWN_BACKUP_FORMAT", "{e}");
        assert!(e.to_string().contains("9.0.0"), "{e}");
    }

    #[test]
    fn the_cluster_key_is_kept_per_release_and_opens_only_there() {
        let dir = tempfile::tempdir().unwrap();
        let k_c = [3; 32];
        assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &k_c).unwrap());
        assert!(!keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &k_c).unwrap());
        assert!(keep_cluster_key(dir.path(), "1.1.0", &[2; 32], &k_c).unwrap());
        assert!(keep_cluster_key(dir.path(), "../x", &[2; 32], &k_c).is_err());
        // A kept copy that opens to nothing, or to another key, is refused and left in place.
        assert!(keep_cluster_key(dir.path(), "1.0.0", &[9; 32], &k_c).is_err());
        assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &[4; 32]).is_err());
        assert_eq!(cluster_key_from(dir.path(), &[1; 32]).unwrap(), k_c);
        assert_eq!(cluster_key_from(dir.path(), &[2; 32]).unwrap(), k_c);
        let e = cluster_key_from(dir.path(), &[9; 32]).unwrap_err();
        assert!(e.to_string().contains("\"1.0.0\", \"1.1.0\""), "{e}");
    }

    #[test]
    fn code_is_kept_sealed_and_read_back_only_when_it_matches_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"\0asm component".to_vec();
        let hash = hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes));
        assert!(keep_code(dir.path(), &[7; 32], &hash, &bytes).unwrap());
        assert!(!keep_code(dir.path(), &[7; 32], &hash, &bytes).unwrap());
        let raw = std::fs::read(dir.path().join(CODE).join(&hash)).unwrap();
        assert!(!raw.windows(9).any(|w| w == b"component"), "sealed on disk");
        assert_eq!(
            code(dir.path(), &[7; 32]).unwrap(),
            vec![(hash.clone(), bytes)]
        );
        assert!(
            code(dir.path(), &[8; 32]).unwrap().is_empty(),
            "another cluster's"
        );
        // Bytes kept under another hash are not taken.
        assert!(keep_code(dir.path(), &[7; 32], "00ff", b"other").unwrap());
        assert_eq!(code(dir.path(), &[7; 32]).unwrap().len(), 1);
    }

    #[test]
    fn the_manifest_key_matches_its_known_answer() {
        // HMAC-SHA256([7; 32], "calimero.backup.manifest.v1"), as every node of
        // every release derives it.
        assert_eq!(
            hex::encode(tag(&[7; 32], MANIFEST_LABEL)),
            "1be60017d3afba7725d99b941761ca8a2797c39a33b0edb3c2ed51613d53570d"
        );
        let m = manifest("app", &file_name(1, 2, "1-1-abc"));
        let mut keys: Vec<String> = serde_json::to_value(&m)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "app",
                "format",
                "group",
                "index",
                "merod",
                "node",
                "release",
                "sha256",
                "snapshotId",
                "writtenAt"
            ]
        );
    }

    #[test]
    fn the_file_key_matches_its_known_answer() {
        assert_eq!(
            hex::encode(file_key(&[7; 32], "app")),
            "fd6f5681b66993559e8d5027662473049b1a25fe667a1383454003d7db41fdf6"
        );
    }

    #[test]
    fn the_cluster_identity_matches_its_known_answer() {
        // HMAC-SHA256([1; 32], "calimero.cluster-identity.v1") as the Ed25519 seed.
        let key = cluster_identity_key(&[1; 32]);
        assert_eq!(
            hex::encode(key.to_bytes()),
            "e0dbdecf4f52790ed642083a9a60385823234a1334b17efb432568cab988a4db"
        );
        assert_eq!(
            hex::encode(key.verifying_key().to_bytes()),
            "c0bfb91fd240b8b36345da220f2a4040028c563d3499d01af91919e90fe1990a"
        );
        assert_ne!(
            key.verifying_key(),
            cluster_identity_key(&[2; 32]).verifying_key()
        );
    }
}
