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
//! swapped for another is refused ([`find`]). A restore or founding that names no
//! backup takes the newest only where nothing contradicts it ([`find_newest`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use calimero_log::store::Sealer;
use ring::hmac;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

pub mod build;
pub mod chain;
pub mod copy;
pub mod pack;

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
    #[cfg(feature = "testing")]
    crate::testing::identity_key_derived();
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
    /// The subjects of the groups the node stopped holding while the backup ran, holds nothing of
    /// yet, or left to their leader, which answered while this node's copy was behind.
    pub skipped: Vec<String>,
    /// The groups whose backup may be behind their leader: no leader confirmed what this node
    /// had applied, or the node still gets its first copy of the app and backed up nothing. A
    /// group whose snapshot does not come is an error.
    pub behind: Vec<BehindGroup>,
    /// The subjects in `backed_up` whose backup does not open: an operator's backup then fails.
    #[serde(skip)]
    pub unreadable: Vec<String>,
}

/// A group [`BackupReport::behind`] names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BehindGroup {
    /// Its subject, as [`BackupReport::backed_up`] names it.
    pub subject: String,
    /// The index of the snapshot backed up; `null` while the node still gets its first copy.
    pub index: Option<u64>,
    /// What the node had applied of it: as `index`.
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
    /// The log index it is at (`None`: no backup can be named the newest).
    pub index: Option<u64>,
    /// When its manifest says it was written, Unix seconds (`None` as `index`).
    pub written_at: Option<u64>,
    /// Whether the pass backed the group up, and its newest backup and the cluster key's copy opened.
    pub good: bool,
    /// Why it is not good, `None` when it is.
    pub reason: Option<String>,
}

/// Why a group's newest backup is not good ([`GroupBackup::reason`]).
pub(crate) mod reason {
    pub(crate) const FAILED: &str = "failed"; // the pass could not back the group up
    pub(crate) const STOPPED: &str = "stopped"; // the group's Raft core is stopped on this node
    pub(crate) const BEHIND: &str = "behind"; // backed up, though no leader confirmed it as current
    pub(crate) const UNREADABLE: &str = "unreadable"; // it or its manifest does not open
    pub(crate) const UNCLEAR: &str = "unclear"; // log indexes and times name different files
    pub(crate) const KEY_COPY: &str = "keyCopy"; // the cluster key's copy does not open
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
    group: u64,
    pub(crate) found: GroupBackup,
    /// The newest file and its manifest as they last opened: unchanged, they are not read again.
    opened: Option<[Option<FileStamp>; 2]>,
    /// The newest backup's file, when it does not open.
    pub(crate) damaged: Option<String>,
    /// Its directory when it was last listed, and when that was.
    listed: Option<(Directory, Instant)>,
    seen: Seen,
}

impl CheckedGroup {
    /// Whether the directory names a newest backup and it opened, whatever else the pass met.
    pub(crate) const fn newest_opens(&self) -> bool {
        self.opened.is_some()
    }

    fn judge(mut self, wrong: Option<&str>) -> Self {
        self.found.good = wrong.is_none();
        self.found.reason = wrong.map(str::to_owned);
        self
    }

    /// Whether what it found of `group` still stands, with its directory now `listed`.
    fn stands(&self, group: u64, listed: Option<&(Directory, Instant)>) -> bool {
        let same = self.listed.as_ref().zip(listed);
        self.group == group
            && same.is_some_and(|(then, now)| then.0 == now.0 && now.1 - then.1 < RELIST_AFTER)
            && self.still_opens()
    }

    /// Whether the newest file and its manifest opened, and are still as they were then.
    fn still_opens(&self) -> bool {
        let same = |f: &Option<FileStamp>| f.is_some() && *f == f.clone().and_then(|f| stamp(f.0));
        self.opened.as_ref().is_some_and(|o| o.iter().all(same))
    }
}

/// What a pass did with a group it covered, for [`check_newest`].
#[derive(Clone, Debug)]
pub(crate) struct Covered {
    pub(crate) subject: String,
    pub(crate) group: u64,
    /// The index of the backup the directory now holds of it.
    pub(crate) index: Option<u64>,
    /// Why that is not a good backup, whatever the files say: one of [`reason`]'s.
    pub(crate) fault: Option<&'static str>,
}

/// A file as its directory lists it: path, size and modification time.
pub(crate) type FileStamp = (PathBuf, u64, std::time::SystemTime);

/// When each manifest that opened before says its backup was written, by a hash of the manifest's
/// [`FileStamp`]: a directory keeps one per backup.
type Seen = HashMap<u64, u64>;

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
        let mut found = group.found.clone();
        if found.good && !self.key_copy.good {
            found.good = false;
            found.reason = Some(reason::KEY_COPY.to_owned());
        }
        found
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
    let kept = read_at_most(&file, MAX_KEY_FILE_BYTES)?
        .and_then(|bytes| crate::cluster_key::unwrap(storage_key, &bytes).ok());
    if kept != Some(*cluster_key) {
        eyre::bail!(
            "{} does not open to this cluster's key with this node's storage key; move it away \
             and the next backup writes a new copy",
            file.display()
        );
    }
    Ok(missing)
}

/// The bytes of the file at `path`, `None` when it holds more than `max`.
fn read_at_most(path: &Path, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let _n = std::fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max).then_some(bytes))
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
        if !plain_name(&name) {
            continue;
        }
        let Some(bytes) = read_at_most(&entry.path(), MAX_KEY_FILE_BYTES)? else {
            continue;
        };
        if let Ok(key) = crate::cluster_key::unwrap(storage_key, &bytes) {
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
    put_file(
        &path,
        hash,
        &code_sealer(cluster_key).seal(hash.as_bytes(), bytes)?,
    )?;
    Ok(true)
}

/// Write `name` in `dir` whole or not at all: under a temporary name, made durable, then renamed.
fn put_file(dir: &Path, name: &str, bytes: &[u8]) -> eyre::Result<()> {
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::File::open(&tmp)?.sync_all()?;
    std::fs::rename(&tmp, dir.join(name))?;
    sync_dir(dir)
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
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(e) => {
            warn!(error_kind = ?e.kind(), "the backups' code directory does not list; the apps' code is left out");
            return Ok(Vec::new());
        }
    };
    let sealer = code_sealer(cluster_key);
    let mut out = Vec::new();
    let mut damaged = 0_usize;
    for entry in entries {
        let entry = entry?;
        let hash = entry.file_name().to_string_lossy().into_owned();
        if !plain_name(&hash) {
            continue;
        }
        let bytes = read_at_most(&entry.path(), MAX_CODE_FILE_BYTES)?
            .and_then(|sealed| sealer.open(hash.as_bytes(), &sealed).ok())
            .filter(|b| hex::encode(ring::digest::digest(&ring::digest::SHA256, b)) == hash);
        match bytes {
            Some(bytes) => out.push((hash, bytes)),
            None => damaged += 1,
        }
    }
    if damaged > 0 {
        warn!(
            files = damaged,
            "code files of the backups do not open; they are left out"
        );
    }
    Ok(out)
}

/// How many organizations have a directory of tenant backups in `dir` and are not `known`.
pub(crate) fn tenants_beside(dir: &Path, known: impl Fn(&str) -> bool) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.strip_prefix("tenant-").is_some_and(|org| !known(org)))
        .count()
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

const SETTLED: Duration = Duration::from_secs(3); // longer than any file system's clock ticks
pub(crate) const RELIST_AFTER: Duration = Duration::from_secs(10 * 60); // operator.mdx names it
const MANIFEST_MAGIC: &[u8] = b"calimero.backup-manifest.v1\n";
const MANIFEST_LABEL: &str = "calimero.backup.manifest.v1";

/// What a backup records about itself (sealed beside the snapshot file as
/// `{name}.manifest`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    /// The backup format ([`FORMAT`]); a release reads the formats up to its own.
    pub format: u32,
    /// The `merod` release that wrote it: a node of an older one does not restore it
    /// ([`Found::check_release`]). `0.0.0` counts as older than any release.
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
    #[error(
        "{file} was written in backup format {format} (by merod {merod}), which this \
         release does not read (formats 0 to {FORMAT}); restore it on that release or a newer one"
    )]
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

/// `why` the backup file `file` (`{subject}/{name}`) is not good.
fn bad(file: &str, why: impl std::fmt::Display) -> BackupError {
    BackupError::Bad(format!("{file}: {why}"))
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

/// Refuses `file`, which merod `backup` wrote, when that is newer than `own`.
fn check_release(file: &str, backup: &str, own: &str) -> Result<(), BackupError> {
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
fn parse_name(name: &str) -> Option<(u64, u64, &str)> {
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

/// SHA-256 of a file, hex, read in pieces.
pub fn file_sha256(path: &Path) -> eyre::Result<String> {
    sha256_of(std::fs::File::open(path)?)
}

fn sha256_of(mut file: impl Read) -> eyre::Result<String> {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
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

/// A backup whose manifest opened.
#[derive(Clone, Debug)]
struct Candidate {
    written_at: u64,
    group: u64,
    index: u64,
    name: String,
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
/// manifests that opened before said; answers it as it is now.
///
/// # Errors
/// [`BackupError::NotFound`] only where the directory is not there, or lists no backup that
/// counts; else a directory that does not list, a backup that does not open, one in an unknown
/// format, or no clear newest.
fn newest(
    dir: &Path,
    cluster_key: &[u8; 32],
    subject: &str,
    counts: impl Fn(u64, &str) -> bool,
    seen: &Seen,
) -> (Seen, Result<Candidate, BackupError>) {
    let at = dir.join(subject);
    let mut now = Seen::new();
    let mut groups: BTreeMap<u64, OfGroup> = BTreeMap::new();
    let names = match backup_names(&at) {
        Ok(names) => names,
        Err(e) => {
            let e = bad(subject, format_args!("the directory does not list: {e}"));
            return (now, Err(e));
        }
    };
    for name in names {
        let Some((index, group, _id)) = parse_name(&name).filter(|(_, g, _)| counts(*g, &name))
        else {
            continue;
        };
        let stamp = stamp(manifest_path(&at, &name)).map(|s| {
            let mut h = DefaultHasher::new();
            s.hash(&mut h);
            h.finish()
        });
        let known = stamp.and_then(|s| seen.get(&s).copied());
        let written_at = match known {
            Some(w) => Ok(w),
            None => match read_manifest(&at, cluster_key, subject, &name) {
                Err(e @ BackupError::UnknownFormat { .. }) => return (now, Err(e)),
                Ok(Some(m)) => Ok(m.written_at),
                Ok(None) => Err(format!(
                    "{subject}/{name}: it has no manifest, so nothing proves which index it is \
                     at; copy its {MANIFEST_SUFFIX} file beside it"
                )),
                Err(e) => Err(e.to_string()),
            },
        };
        let of = groups.entry(group).or_default();
        match written_at {
            Ok(written_at) => {
                if let Some(s) = stamp {
                    let _none = now.insert(s, written_at);
                }
                of.good.push(Candidate {
                    written_at,
                    group,
                    index,
                    name,
                });
            }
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
    (now, found)
}

/// The names of the backup files `at` holds, or held: a manifest left without its file counts.
/// None when nothing is at `at`.
fn backup_names(at: &Path) -> std::io::Result<BTreeSet<String>> {
    let entries = match std::fs::read_dir(at) {
        // A link that leads nowhere is not a directory that was never made.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && at.symlink_metadata().is_err() => {
            return Ok(BTreeSet::new())
        }
        entries => entries?,
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        let _new = names.insert(
            name.strip_suffix(MANIFEST_SUFFIX)
                .unwrap_or(&name)
                .to_owned(),
        );
    }
    Ok(names)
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
    let (_seen, newest) = newest(dir, cluster_key, subject, counts, &Seen::new());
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

/// Check the newest backup of a group a pass covered: there is one ([`newest`]), at the index
/// the pass backed up, and it and every frame of it open. `last` is what the pass before found.
pub(crate) fn check_newest(
    dir: &Path,
    cluster_key: &[u8; 32],
    covered: &Covered,
    last: Option<&CheckedGroup>,
) -> CheckedGroup {
    let (subject, group) = (covered.subject.as_str(), covered.group);
    // Before it is listed, so a change made meanwhile shows in the next pass.
    let listed =
        Directory::settled(&dir.join(subject), SystemTime::now()).map(|d| (d, Instant::now()));
    if let Some(last) = last.filter(|l| l.stands(group, listed.as_ref())) {
        let elsewhere = covered.index.is_some() && covered.index != last.found.index;
        return last
            .clone()
            .judge(covered.fault.or(elsewhere.then_some(reason::UNCLEAR)));
    }
    let none = Seen::new();
    let (seen, newest) = newest(
        dir,
        cluster_key,
        subject,
        |g, _| g == group,
        last.map_or(&none, |l| &l.seen),
    );
    let (mut opened, mut damaged) = (None, None);
    let (found, wrong) = match newest {
        Err(e) => {
            let unclear = matches!(e, BackupError::Unclear { .. });
            let wrong = if unclear {
                reason::UNCLEAR
            } else {
                reason::UNREADABLE
            };
            (GroupBackup::default(), Some(wrong))
        }
        Ok(c) => {
            let at = dir.join(subject);
            let files = [stamp(at.join(&c.name)), stamp(manifest_path(&at, &c.name))];
            let opens = last.is_some_and(|l| l.opened.as_ref() == Some(&files))
                || opens_whole(&at, cluster_key, subject, &c.name).unwrap_or(false);
            opened = opens.then_some(files);
            damaged = (!opens).then(|| c.name.clone());
            let wrong = if !opens {
                Some(reason::UNREADABLE)
            } else if covered.index.is_some_and(|i| i != c.index) {
                Some(reason::UNCLEAR)
            } else {
                None
            };
            let found = GroupBackup {
                index: Some(c.index),
                written_at: Some(c.written_at),
                ..GroupBackup::default()
            };
            (found, wrong)
        }
    };
    let checked = CheckedGroup {
        group,
        found,
        opened,
        damaged,
        listed,
        seen,
    };
    // A file that does not open says more than that this pass could not replace it.
    let unreadable = checked.damaged.is_some() && covered.fault == Some(reason::FAILED);
    let fault = covered.fault.filter(|_| !unreadable);
    checked.judge(fault.or(wrong))
}

/// A directory as it last changed: a file that comes, goes or is renamed changes its `ctime`,
/// which no copy or tool sets back.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Directory {
    inode: (u64, u64),
    changed: (i64, i64),
}

impl Directory {
    /// The one at `at`, unless it changed in the last [`SETTLED`] or, by this clock, later than
    /// `now`: another change could then show the same time.
    fn settled(at: &Path, now: SystemTime) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;

        let m = std::fs::metadata(at).ok()?;
        let changed = UNIX_EPOCH + Duration::from_secs(m.ctime().try_into().ok()?);
        (now.duration_since(changed).ok()? > SETTLED).then(|| Self {
            inode: (m.dev(), m.ino()),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }
}

/// Whether backup `name` in `app_dir` is the file its manifest names and every frame of it opens,
/// read once from the disk.
pub(crate) fn opens_whole(
    app_dir: &Path,
    cluster_key: &[u8; 32],
    app_id: &str,
    name: &str,
) -> eyre::Result<bool> {
    let Some(m) = read_manifest(app_dir, cluster_key, app_id, name)? else {
        return Ok(false);
    };
    let mut file = Hashed {
        file: std::fs::File::open(app_dir.join(name))?,
        read: ring::digest::Context::new(&ring::digest::SHA256),
    };
    calimero_log::read_snapshot(cluster_key, m.group, &m.snapshot_id, &mut file, |_, _| {
        Ok(())
    })?;
    Ok(hex::encode(file.read.finish()) == m.sha256)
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

pub(crate) fn stamp(path: PathBuf) -> Option<FileStamp> {
    let m = std::fs::metadata(&path).ok()?;
    Some((path, m.len(), m.modified().ok()?))
}

fn manifest_path(app_dir: &Path, name: &str) -> PathBuf {
    app_dir.join(format!("{name}{MANIFEST_SUFFIX}"))
}

/// The manifest of `app_id`'s backup file `name` in `app_dir`, which must name that file
/// (`None`: it has none).
fn read_manifest(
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
    let m = open_manifest(cluster_key, app_id, name, &bytes)?;
    if m.app != app_id || parse_name(name) != Some((m.index, m.group, m.snapshot_id.as_str())) {
        return Err(not_the_one(&file));
    }
    Ok(Some(m))
}

fn not_the_one(file: &str) -> BackupError {
    bad(file, "the file is not the one its manifest names")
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
    let app_dir = dir.join(app_id);
    let file = format!("{app_id}/{name}");
    let (index, group, snapshot_id) = parse_name(name)
        .ok_or_else(|| BackupError::Bad(format!("{name:?} is not a backup file name")))?;
    let path = app_dir.join(name);
    if !path.is_file() {
        return Err(BackupError::NotFound(format!("of {app_id} named {name}")));
    }
    let manifest = read_manifest(&app_dir, cluster_key, app_id, name)?;
    if manifest.is_none() && snapshot_id.split('-').next() != Some(index.to_string().as_str()) {
        return Err(bad(
            &file,
            "it has no manifest, and its name gives another index than its snapshot's",
        ));
    }
    let sha256 = file_sha256(&path).map_err(|e| bad(&file, e))?;
    if manifest.as_ref().is_some_and(|m| m.sha256 != sha256) {
        return Err(not_the_one(&file));
    }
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
fn open_plain(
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
fn open_sealed(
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
const UNPROVEN: &str = "-unproven";

/// [`stored_id`] of a state that nothing proves.
#[must_use]
pub fn unproven_id(app: &str, id: &str) -> String {
    format!("{}{UNPROVEN}", stored_id(app, id))
}

/// Copy the snapshot file `snapshot` of `manifest.app` into `dir` as a backup, with its manifest
/// beside it.
/// Answers whether it wrote one (`false`: that backup is there already, and good). One that does
/// not open is replaced only from a `snapshot` that opens; else that is an error.
pub fn write(
    dir: &Path,
    cluster_key: &[u8; 32],
    snapshot: &Path,
    manifest: &Manifest,
) -> eyre::Result<bool> {
    let id = stored_id(&manifest.app, &manifest.snapshot_id);
    write_as(dir, cluster_key, snapshot, manifest, id)
}

/// [`write`], with `id` as the backup's snapshot id.
fn write_as(
    dir: &Path,
    cluster_key: &[u8; 32],
    snapshot: &Path,
    manifest: &Manifest,
    id: String,
) -> eyre::Result<bool> {
    let path = dir.join(&manifest.app);
    std::fs::create_dir_all(&path)?;
    let live_id = manifest.snapshot_id.clone();
    let mut manifest = manifest.clone();
    manifest.snapshot_id = id;
    let name = file_name(manifest.index, manifest.group, &manifest.snapshot_id);
    let out = path.join(&name);
    if out.exists() {
        if opens_whole(&path, cluster_key, &manifest.app, &name).unwrap_or(false) {
            return Ok(false);
        }
        // Another copy of a snapshot that does not open is no better.
        calimero_log::read_snapshot_file(
            cluster_key,
            manifest.group,
            &live_id,
            snapshot,
            |_, _| Ok(()),
        )?;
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
    let manifest_path = manifest_path(&path, &name);
    std::fs::write(
        &manifest_path,
        seal_manifest(cluster_key, &name, &manifest)?,
    )?;
    std::fs::File::open(&manifest_path)?.sync_all()?;
    std::fs::rename(&tmp, &out)?;
    sync_dir(&path)?;
    Ok(true)
}

/// Moves the backup `name` and its manifest from the directory `from` into `to`, on the same disk.
fn move_backup(from: &Path, to: &Path, name: &str) -> eyre::Result<()> {
    std::fs::create_dir_all(to)?;
    // The manifest first, as when one is written: a stop between the two leaves it alone, and no
    // backup without one.
    let manifest = manifest_path(to, name);
    std::fs::rename(manifest_path(from, name), &manifest)?;
    if let Err(e) = std::fs::rename(from.join(name), to.join(name)) {
        let _gone = std::fs::remove_file(&manifest);
        return Err(e.into());
    }
    sync_dir(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log_safe::tests::logged;

    /// For a search that every backup counts in.
    const ANY: fn(u64, &str) -> bool = |_, _| true;

    #[test]
    fn a_backup_moves_after_its_manifest() {
        let [from, to] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let name = "1.3.a.snap";
        for path in [from.path().join(name), manifest_path(from.path(), name)] {
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::create_dir(manifest_path(to.path(), name)).unwrap();
        let _e = move_backup(from.path(), to.path(), name).unwrap_err();
        assert!(!to.path().join(name).exists());
    }

    #[test]
    fn a_backup_that_does_not_move_whole_leaves_no_manifest() {
        let [from, to] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let name = "1.3.a.snap";
        for path in [from.path().join(name), manifest_path(from.path(), name)] {
            std::fs::write(path, b"x").unwrap();
        }
        let blocks = to.path().join(name);
        std::fs::create_dir(&blocks).unwrap();
        let _e = move_backup(from.path(), to.path(), name).unwrap_err();
        assert!(!manifest_path(to.path(), name).exists());
    }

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

    #[test]
    fn a_damaged_backup_is_written_again_only_from_a_snapshot_that_opens() {
        let key = [7; 32];
        let name = file_name(9, 3, "9-9-9");
        let dir = backed_up(&key, SYSTEM, &name);
        let (snap, m) = (dir.path().join("source.snap"), manifest(SYSTEM, &name));
        let copy = dir.path().join(SYSTEM).join(&name);
        let good = std::fs::read(&snap).unwrap();
        let mut damaged = good.clone();
        *damaged.last_mut().unwrap() ^= 1;

        std::fs::write(&copy, &damaged).unwrap();
        std::fs::write(&snap, &damaged).unwrap();
        assert!(write(dir.path(), &key, &snap, &m).is_err());
        assert_eq!(std::fs::read(&copy).unwrap(), damaged);
        std::fs::write(&snap, &good).unwrap();
        assert!(write(dir.path(), &key, &snap, &m).unwrap());
        assert_eq!(std::fs::read(&copy).unwrap(), good);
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
        let found = find_newest(dir.path(), &key, "app", ANY).unwrap();
        assert_eq!((found.index, found.group), (42, 3));
        assert_eq!(found.snapshot_id, "42-1-abc-k");
        assert_eq!(found.format(), FORMAT);
        assert_eq!(find(dir.path(), &key, "app", &name).unwrap().name, name);

        // Another cluster's key opens no manifest.
        let e = find_newest(dir.path(), &[8; 32], "app", ANY).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        // Moved under another app, it is refused.
        std::fs::rename(dir.path().join("app"), dir.path().join("other")).unwrap();
        let e = find_newest(dir.path(), &key, "other", ANY).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        std::fs::rename(dir.path().join("other"), dir.path().join("app")).unwrap();
        // Another file under its name is refused.
        std::fs::write(dir.path().join("app").join(&name), b"swapped").unwrap();
        let e = find_newest(dir.path(), &key, "app", ANY).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        // Names are file names only.
        for bad_name in ["../app/x.snap", "x", ".hidden.snap"] {
            let e = find(dir.path(), &key, "app", bad_name).unwrap_err();
            assert_eq!(e.code(), "BAD_BACKUP", "{bad_name}: {e}");
        }
        let e = find(dir.path(), &key, "app", "00000000000000000001.3.x.snap").unwrap_err();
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
        let found = find_newest(dir.path(), &key, SYSTEM, ANY).unwrap();
        assert_eq!(found.snapshot_id, "4-1-abc");
        assert_eq!(std::fs::read(&found.path).unwrap(), b"frames");
    }

    #[test]
    fn a_backup_without_a_manifest_is_format_0_and_taken_only_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("app");
        std::fs::create_dir_all(&at).unwrap();
        let name = file_name(5, 2, "5-1-abc");
        std::fs::write(at.join(&name), b"frames").unwrap();
        let found = find(dir.path(), &[7; 32], "app", &name).unwrap();
        assert_eq!(found.format(), 0);
        assert!(found.manifest.is_none());
        found.check_release("0.0.1").unwrap();
        let e = find_newest(dir.path(), &[7; 32], "app", ANY).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        assert!(e.to_string().contains(&name), "{e}");

        // The frames are sealed for the snapshot id, which says the index the name must give.
        let renamed = file_name(50, 2, "5-1-abc");
        std::fs::rename(at.join(&name), at.join(&renamed)).unwrap();
        let e = find(dir.path(), &[7; 32], "app", &renamed).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    }

    /// Add to `dir` a backup of `app` at `index` of `group`, written at `written_at`; its name.
    fn add_backup(dir: &Path, app: &str, index: u64, group: u64, written_at: u64) -> String {
        let source = tempfile::tempdir().unwrap();
        let snap = source.path().join("source.snap");
        let id = format!("{index}-1-{written_at}");
        let m = Manifest {
            written_at,
            ..manifest(app, &file_name(index, group, &id))
        };
        calimero_log::write_snapshot_file(&[7; 32], group, &id, &snap, &plain_rows()).unwrap();
        assert!(write(dir, &[7; 32], &snap, &m).unwrap());
        file_name(index, group, &stored_id(app, &id))
    }

    #[test]
    fn the_newest_backup_is_taken_only_where_index_and_time_agree() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("app");
        let newest = |group: Option<u64>| {
            let of = |g, _: &str| group.is_none_or(|only| only == g);
            find_newest(dir.path(), &[7; 32], "app", of)
        };
        assert_eq!(newest(None).unwrap_err().code(), "BACKUP_NOT_FOUND");
        let _first = add_backup(dir.path(), "app", 10, 3, 100);
        let second = add_backup(dir.path(), "app", 20, 3, 200);
        std::fs::write(at.join("zz.snap"), b"no backup").unwrap();
        std::fs::write(at.join("99.3.99-1-a.snap"), b"no backup").unwrap();
        assert_eq!(newest(None).unwrap().name, second);

        // Written later at a lower index: by a node that was behind, or since a founding.
        let behind = add_backup(dir.path(), "app", 15, 3, 300);
        let e = newest(None).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        for part in [&second, &behind, "index 20", "index 15", "200", "300"] {
            assert!(e.to_string().contains(part), "{part}: {e}");
        }
        assert_eq!(
            find(dir.path(), &[7; 32], "app", &second).unwrap().index,
            20,
            "named, it is taken"
        );
        // Another group's do not count when the group is known.
        let other = add_backup(dir.path(), "app", 2, 4, 400);
        assert_eq!(newest(Some(4)).unwrap().name, other);
        assert_eq!(newest(None).unwrap_err().code(), "BAD_BACKUP");

        std::fs::remove_file(at.join(&second)).unwrap();
        std::fs::remove_file(manifest_path(&at, &second)).unwrap();
        assert_eq!(newest(Some(3)).unwrap().name, behind);

        // One without a manifest stops it only where it could be the newest.
        std::fs::write(at.join(file_name(12, 3, "12-1-a")), b"x").unwrap();
        assert_eq!(newest(Some(3)).unwrap().name, behind);
        let last = file_name(16, 3, "16-1-a");
        std::fs::write(at.join(&last), b"x").unwrap();
        let e = newest(Some(3)).unwrap_err();
        assert!(e.to_string().contains(&last), "{e}");
    }

    #[test]
    fn between_groups_the_one_whose_newest_backup_was_written_last_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let newest = |counts: fn(u64, &str) -> bool| {
            find_newest(dir.path(), &[7; 32], "app", counts).map(|f| f.name)
        };
        let _lower = add_backup(dir.path(), "app", 80, 3, 100);
        let of_3 = add_backup(dir.path(), "app", 90, 3, 200);
        let _before = add_backup(dir.path(), "app", 4, 5, 150);
        assert_eq!(newest(ANY).unwrap(), of_3);
        let _tie = add_backup(dir.path(), "app", 1, 2, 200);
        assert_eq!(newest(ANY).unwrap(), of_3, "the higher group");
        let of_5 = add_backup(dir.path(), "app", 5, 5, 201);
        assert_eq!(newest(ANY).unwrap(), of_5, "whatever its index");
        assert_eq!(newest(|g, _| g != 5).unwrap(), of_3);

        // Files 4 and 5 are good, but not the newest: none of an earlier group's stands in either.
        let bare = file_name(6, 5, "6-1-a");
        std::fs::write(dir.path().join("app").join(&bare), b"x").unwrap();
        let e = newest(ANY).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        assert!(e.to_string().contains(&bare), "{e}");
    }

    #[test]
    fn a_file_over_its_limit_is_not_read_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"1234").unwrap();
        assert_eq!(read_at_most(&path, 4).unwrap().unwrap(), b"1234");
        assert_eq!(read_at_most(&path, 3).unwrap(), None);
    }

    /// Two backups of each subject, and a check of them made once their directories were settled.
    fn settled_checks(subjects: &[&str], dir: &Path) -> Vec<(Covered, CheckedGroup)> {
        for s in subjects {
            let _older = add_backup(dir, s, 4, 3, 4);
            let _newest = add_backup(dir, s, 9, 3, 5);
        }
        std::thread::sleep(SETTLED + Duration::from_millis(1100));
        let check = |s: &&str| {
            let covered = Covered {
                subject: (*s).to_owned(),
                group: 3,
                index: Some(9),
                fault: None,
            };
            let mut good = check_newest(dir, &[7; 32], &covered, None);
            assert!(good.found.good && good.listed.is_some(), "{s}");
            // Of no file: gone once the directory is listed again.
            let _none = good.seen.insert(0, 0);
            (covered, good)
        };
        subjects.iter().map(check).collect()
    }

    #[test]
    fn a_backup_directory_is_listed_again_once_it_changed_and_after_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let subjects = ["same", "came", "went", "replaced", "damaged", "swapped"];
        let checks = settled_checks(&subjects, dir.path());
        let of = |s: &str| checks.iter().find(|(c, _)| c.subject == s).unwrap();
        let check = |c: &Covered, last: &CheckedGroup| {
            let now = check_newest(dir.path(), &[7; 32], c, Some(last));
            (!now.seen.contains_key(&0), now)
        };

        let (covered, good) = of("same");
        let (listed, again) = check(covered, good);
        assert!(!listed && again.found == good.found);
        assert!(!check(covered, &again).0, "nor the time after");
        let mut long_ago = again;
        long_ago.listed.as_mut().unwrap().1 -= RELIST_AFTER;
        assert!(check(covered, &long_ago).0, "after a while");
        let mut elsewhere = good.clone();
        elsewhere.listed.as_mut().unwrap().0.inode = of("came").1.listed.as_ref().unwrap().0.inode;
        assert!(check(covered, &elsewhere).0, "another directory, as old");
        let moved = Covered {
            group: 4,
            index: None,
            ..covered.clone()
        };
        assert!(!check(&moved, good).1.found.good, "another group's");
        let earlier = Covered {
            index: Some(8),
            ..covered.clone()
        };
        let (listed, unclear) = check(&earlier, good);
        assert!(!listed);
        assert_eq!(unclear.found.reason.as_deref(), Some(reason::UNCLEAR));

        // Each directory's own times are put back, as a copy that keeps them does.
        let at = |s: &str| dir.path().join(s);
        let older = |s: &str| {
            let names = backup_names(&at(s)).unwrap();
            at(s).join(names.first().unwrap())
        };
        let newest = |s: &str| {
            let names = backup_names(&at(s)).unwrap();
            at(s).join(names.last().unwrap())
        };
        let then: Vec<_> = subjects
            .iter()
            .map(|s| std::fs::metadata(at(s)).unwrap().modified().unwrap())
            .collect();
        let _came = add_backup(dir.path(), "came", 20, 3, 6);
        std::fs::remove_file(older("went")).unwrap();
        let other = at("replaced").join("other");
        std::fs::write(&other, b"x").unwrap();
        std::fs::rename(other, older("replaced")).unwrap();
        std::fs::write(newest("damaged"), b"x").unwrap();
        std::fs::rename(at("swapped"), at("before")).unwrap();
        let _status = std::process::Command::new("cp")
            .arg("-Rp")
            .args([at("before"), at("swapped")])
            .status()
            .unwrap();
        for (s, then) in subjects.iter().zip(then) {
            if *s == "damaged" {
                continue; // its directory did not change
            }
            let d = std::fs::File::open(at(s)).unwrap();
            d.set_modified(then).unwrap();
        }
        let changed = || {
            for s in ["came", "went", "replaced", "swapped"] {
                let (covered, good) = of(s);
                assert!(check(covered, good).0, "{s}");
            }
            assert_eq!(check(&of("came").0, &of("came").1).1.found.index, Some(20));
            let (_, damaged) = check(&of("damaged").0, &of("damaged").1);
            assert_eq!(damaged.found.reason.as_deref(), Some(reason::UNREADABLE));
        };
        changed();
        let settled = |now| Directory::settled(&at("came"), now).is_some();
        assert!(!settled(SystemTime::now()), "too recent");
        std::thread::sleep(SETTLED + Duration::from_millis(1100));
        assert!(settled(SystemTime::now()));
        let set_back = SystemTime::now() - Duration::from_secs(3600);
        assert!(!settled(set_back), "the clock was set back");
        changed();
    }

    #[test]
    fn the_newest_backup_of_a_group_is_good_only_while_it_opens() {
        let key = [7; 32];
        let dir = tempfile::tempdir().unwrap();
        // Of the group the app was in before a restore, at a later index.
        let _old = add_backup(dir.path(), "app", 50, 2, 1);
        let name = add_backup(dir.path(), "app", 9, 3, 5);
        let at = dir.path().join("app");
        let covered = Covered {
            subject: "app".into(),
            group: 3,
            index: Some(9),
            fault: None,
        };
        let check = |last: Option<&CheckedGroup>| check_newest(dir.path(), &key, &covered, last);
        let expect = |index: Option<u64>, reason: Option<&str>| GroupBackup {
            index,
            written_at: index.map(|_| 5),
            good: reason.is_none(),
            reason: reason.map(str::to_owned),
        };
        let good = check(None);
        assert_eq!(good.found, expect(Some(9), None));
        assert_eq!(check(Some(&good)).found, good.found);

        // Whatever the files say, what went wrong in the pass stands.
        let failed = Covered {
            index: None,
            fault: Some(reason::FAILED),
            ..covered.clone()
        };
        assert_eq!(
            check_newest(dir.path(), &key, &failed, Some(&good)).found,
            expect(Some(9), Some("failed"))
        );
        // A later index than the pass backed up: a restore would not take this pass's.
        let earlier = Covered {
            index: Some(8),
            ..covered.clone()
        };
        assert_eq!(
            check_newest(dir.path(), &key, &earlier, None).found,
            expect(Some(9), Some("unclear"))
        );

        // Damaged since: the last pass's answer does not stand.
        let file = at.join(&name);
        let bytes = std::fs::read(&file).unwrap();
        let written = std::fs::metadata(&file).unwrap().modified().unwrap();
        let put = |bytes: &[u8], modified| {
            std::fs::write(&file, bytes).unwrap();
            let f = std::fs::File::options().write(true).open(&file).unwrap();
            f.set_modified(modified).unwrap();
        };
        let mut damaged = bytes.clone();
        *damaged.last_mut().unwrap() ^= 1;
        let later = written + std::time::Duration::from_secs(9);
        put(&damaged, later);
        let unreadable = check(Some(&good));
        assert_eq!(unreadable.found, expect(Some(9), Some("unreadable")));
        // One that opened is not read again while it looks the same; one that did not is, since
        // what kept it from being read may have passed.
        put(&damaged, written);
        assert_eq!(check(Some(&good)).found, good.found);
        put(&bytes, later);
        assert_eq!(check(Some(&unreadable)).found, good.found);
        put(&bytes, written);

        // A manifest that names the file as it is does not make frames that do not open good.
        put(&damaged, later);
        let manifest_file = manifest_path(&at, &name);
        let sealed = std::fs::read(&manifest_file).unwrap();
        let mut m = open_manifest(&key, "app", &name, &sealed).unwrap();
        m.sha256 = file_sha256(&file).unwrap();
        std::fs::write(&manifest_file, seal_manifest(&key, &name, &m).unwrap()).unwrap();
        assert_eq!(check(None).found, expect(Some(9), Some("unreadable")));
        // Nor do frames that open make good a file that is not the one it names.
        put(&bytes, later);
        assert_eq!(check(None).found, expect(Some(9), Some("unreadable")));

        // Whole again, but with no manifest.
        put(&bytes, written);
        std::fs::remove_file(&manifest_file).unwrap();
        assert_eq!(check(None).found, expect(None, Some("unreadable")));
        std::fs::write(&manifest_file, &sealed).unwrap();

        // A manifest that did not open is read again, though it looks the same.
        let stamped = std::fs::metadata(&manifest_file)
            .unwrap()
            .modified()
            .unwrap();
        let put_manifest = |bytes: &[u8]| {
            std::fs::write(&manifest_file, bytes).unwrap();
            let f = std::fs::File::options()
                .write(true)
                .open(&manifest_file)
                .unwrap();
            f.set_modified(stamped).unwrap();
        };
        let mut torn = sealed.clone();
        *torn.last_mut().unwrap() ^= 1;
        put_manifest(&torn);
        let unread = check(None);
        assert_eq!(unread.found, expect(None, Some("unreadable")));
        put_manifest(&sealed);
        assert_eq!(check(Some(&unread)).found, good.found);

        // Written later than this pass's, at a lower index.
        let _behind = add_backup(dir.path(), "app", 7, 3, 6);
        assert_eq!(
            check(Some(&good)).found,
            expect(None, Some("unclear")),
            "a restore would not know which to take"
        );
    }

    #[test]
    fn a_newer_release_or_format_is_refused_clearly() {
        let key = [7; 32];
        let name = file_name(1, 2, "1-1-abc");
        let dir = backed_up(&key, "app", &name);
        let found = find_newest(dir.path(), &key, "app", ANY).unwrap();
        found.check_release("1.0.0").unwrap();
        found.check_release("1.2.0").unwrap();
        let of = |merod: &str| Found {
            manifest: Some(Manifest {
                merod: merod.into(),
                ..found.manifest.clone().unwrap()
            }),
            ..found.clone()
        };
        of("1.0.0+rc.48").check_release("1.0.0").unwrap();
        of("0.0.0").check_release("1.0.0-rc.15").unwrap();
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
        assert!(e.to_string().contains(&format!("app/{name}")), "{e}");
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
        let (kept, log) = logged(|| code(dir.path(), &[7; 32]).unwrap());
        assert_eq!(kept.len(), 1);
        assert!(
            log.contains("do not open") && log.contains("files=1"),
            "{log}"
        );

        std::fs::remove_dir_all(dir.path().join(CODE)).unwrap();
        std::fs::write(dir.path().join(CODE), b"no directory").unwrap();
        let (kept, log) = logged(|| code(dir.path(), &[7; 32]).unwrap());
        assert!(kept.is_empty() && log.contains("does not list"), "{log}");
    }

    #[test]
    fn a_renamed_backup_and_an_unknown_organization_s_are_told() {
        let dir = tempfile::tempdir().unwrap();
        let kept = add_backup(dir.path(), "tenant-acme", 1, 3, 1);
        let newest = add_backup(dir.path(), "tenant-acme", 2, 3, 2);
        let find = || find_newest(dir.path(), &[7; 32], "tenant-acme", ANY).unwrap();
        let (found, log) = logged(find);
        assert!(found.name == newest && log.is_empty(), "{log}");

        let at = dir.path().join("tenant-acme");
        for name in [newest.clone(), format!("{newest}{MANIFEST_SUFFIX}")] {
            std::fs::rename(at.join(&name), at.join(format!("old-{name}"))).unwrap();
        }
        let (found, log) = logged(find);
        assert_eq!(found.name, kept);
        assert!(log.contains("passed over"), "{log}");

        assert_eq!(tenants_beside(dir.path(), |org| org == "acme"), 0);
        assert_eq!(tenants_beside(dir.path(), |_| false), 1);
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
