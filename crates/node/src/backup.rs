//! Encrypted app snapshots in object storage (a directory stands in for a
//! bucket), and the keys the cluster derives per app from its cluster key K_c
//! (`crate::cluster_key`).
//!
//! A backup is the app group's Raft snapshot file as the log wrote it (the
//! system group's a compressed copy of its state, [`copy`]), sealed
//! frame by frame under K_c, beside its manifest ([`Manifest`]): which app,
//! group and index it holds, the file's SHA-256, and the release and backup
//! format that wrote it, sealed under a key derived from K_c and bound to the
//! app and the file name. So a backup opens, and restores, only on a node that
//! holds this cluster's K_c, and a file moved under another app's name or
//! swapped for another is refused ([`find`]). A restore or founding that names no
//! backup takes the newest only where nothing contradicts it ([`find_newest`]).
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/operator/#backups)

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use calimero_log::store::Sealer;
use calimero_log::SteadyFile;
use ring::hmac;
use tracing::{info, warn};

use crate::system::shard::{session_group, SESSION_SHARDS};

pub(crate) mod brought_back;
pub mod build;
pub mod chain;
mod checked;
pub(crate) mod clean_up;
pub mod copy;
mod found;
mod manifest;
pub mod pack;
mod segments;
pub(crate) mod uploads;

use checked::Opened;
pub(crate) use checked::{
    check_newest, reason, stamp, CheckedGroup, Covered, FileStamp, SegmentsKept, RELIST_AFTER,
};
pub use checked::{BackupReport, BehindGroup, Checked, GroupBackup, KeyCopy, PiecesBackup};
use found::backup_names;
pub use found::{find, find_in, find_newest, find_unread, latest, Found, Row};
pub(crate) use found::{instead_of, unread_after};
pub(crate) use manifest::read_manifest;
use manifest::{
    bad, check_release, manifest_aad, manifest_path, manifest_sealer, not_the_one, open_plain,
    open_sealed, parse_name, ManifestHead, MANIFEST_MAGIC,
};
pub use manifest::{
    file_name, open_manifest, seal_manifest, stored_id, unproven_id, BackupError, Manifest, FORMAT,
    MANIFEST_SUFFIX, MAX_MANIFEST_BYTES, MAX_NAME_LEN,
};
use segments::read_note;
pub(crate) use segments::{
    all_waiting, drop_orphans, keep_segment, kept_segment, kept_segments, list_again,
    listed_segments, note_waiting, opens_whole, waiting_of, SegmentHash, Span, Waiting,
};
pub use segments::{segment_name, SEGMENTS};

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

/// The id of a cluster's first founding, for logs of a cluster never founded again: 16 bytes, hex.
#[must_use]
pub fn first_founding(cluster_key: &[u8; 32]) -> String {
    hex::encode(&tag(cluster_key, "calimero.backup.first-founding.v1")[..16])
}

/// `HMAC-SHA256(key, label)`: every key this node derives from another is one.
pub(crate) fn tag(key: &[u8; 32], label: impl AsRef<[u8]>) -> [u8; 32] {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), label.as_ref());
    let mut out = [0; 32];
    out.copy_from_slice(&tag.as_ref()[..32]);
    out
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

/// The subject under which releases before 1.0.0-rc.50 backed session group `k` up.
#[must_use]
pub fn session_subject(k: u32) -> String {
    format!("session-{k}")
}

/// Deletes the backups of the session groups an earlier release left in `dir`, this cluster's. What
/// does not go is tried again at the next call; no session backup is read, so none does harm.
pub(crate) fn drop_session_backups(dir: &Path, cluster_key: &[u8; 32]) {
    let mut gone = 0;
    for k in 0..SESSION_SHARDS {
        let subject = session_subject(k);
        if let Err(e) = drop_backups_of(dir, &subject, session_group(k), cluster_key, &mut gone) {
            let error_kind = e.kind().to_string();
            warn!(subject, %error_kind, "an old backup of a session group does not go; it is tried again");
        }
    }
    if gone > 0 {
        info!(backups = gone, "deleted old backups of session groups");
    }
}

/// Deletes the backups of `subject` in `dir` that are of `group` and whose manifest `cluster_key`
/// opens, counting them in `gone`, then its directory once that is empty. Nothing goes unless the
/// whole directory lists.
fn drop_backups_of(
    dir: &Path,
    subject: &str,
    group: u64,
    cluster_key: &[u8; 32],
    gone: &mut usize,
) -> std::io::Result<()> {
    let at = dir.join(subject);
    match at.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        // A link may lead out of the backup directory.
        Ok(found) if !found.is_dir() => return Ok(()),
        Ok(_) => {}
    }
    for sealed in names(&at)? {
        let Some(name) = sealed.strip_suffix(MANIFEST_SUFFIX) else {
            continue;
        };
        let of_group = parse_name(name).is_some_and(|(_, of, _)| of == group);
        if !of_group || !matches!(read_manifest(&at, cluster_key, subject, name), Ok(Some(_))) {
            continue;
        }
        // The manifest last: it says whose the file is if this stops here.
        uploads::remove(&at.join(name))?;
        uploads::remove(&aside(&at, name))?;
        uploads::remove(&at.join(&sealed))?;
        *gone += 1;
    }
    match std::fs::remove_dir(&at) {
        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        done => done,
    }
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

/// The subjects with backups in `dir`: each directory but the key's and the code's.
fn subjects(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut all = app_names(dir)?;
    all.retain(|n| !matches!(n.as_str(), KEYS | CODE) && dir.join(n).is_dir());
    Ok(all)
}

/// Refuses a backup directory that holds another cluster's backups. It is this cluster's where the
/// copy `release` kept of the key is this cluster's. Without that copy, or with one that does not
/// open, this cluster's key opens at least one backup of every subject there. Answers the subjects
/// of this cluster's directory with none that opens: damaged, or brought here from elsewhere.
pub fn check_ours(
    dir: &Path,
    release: &str,
    storage_key: &[u8; 32],
    cluster_key: &[u8; 32],
) -> eyre::Result<Vec<String>> {
    let use_empty = "back this cluster up into an empty directory of its own";
    let kept = dir.join(KEYS).join(release);
    let (mut ours, mut unknown, mut unopened) = (false, None, Vec::new());
    if kept.exists() {
        let bytes = read_at_most(&kept, MAX_KEY_FILE_BYTES)
            .map_err(|e| naming(&kept, &e))?
            .unwrap_or_default();
        match crate::cluster_key::unwrap(storage_key, &bytes) {
            Ok(k) if k == *cluster_key => ours = true,
            Ok(_) => eyre::bail!(
                "{} holds another cluster's backups: {use_empty}",
                dir.display()
            ),
            Err(e) => unknown = Some(e),
        }
    }
    for subject in subjects(dir)? {
        let at = dir.join(&subject);
        let names = backup_names(&at)?;
        let mut opened = names.iter().rev().filter_map(|name| {
            let _is_a_backup = parse_name(name)?;
            match read_manifest(&at, cluster_key, &subject, name) {
                Ok(manifest) => manifest.map(|_| true),
                Err(e) => Some(!matches!(e, BackupError::Bad(_))),
            }
        });
        match opened.next() {
            None => continue,
            Some(newest) if newest || opened.any(|o| o) => unknown = None,
            Some(_) if ours => unopened.push(subject),
            Some(_) => eyre::bail!(
                "no {subject} backup in {} opens with this cluster's key: {use_empty}",
                dir.display()
            ),
        }
    }
    if let Some(e) = unknown {
        eyre::bail!(
            "the cluster key kept in {} does not open with this node's storage key ({e}), so \
             whose backups it holds is unknown: {use_empty}",
            kept.display()
        );
    }
    Ok(unopened)
}

/// Refuses to back up into `dir` while it holds a backup of `subject`'s group `group` at a higher
/// index than `applied`, this node's: it is behind, or the directory is another founding's.
/// A backup without a manifest does not count, as no restore takes it for the newest. At the highest
/// index it also keeps an older one from being taken.
pub fn check_none_newer(dir: &Path, subject: &str, group: u64, applied: u64) -> eyre::Result<()> {
    let at = dir.join(subject);
    let newest = (backup_names(&at)?.iter())
        .filter(|name| manifest_path(&at, name).exists())
        .filter_map(|name| parse_name(name))
        .filter_map(|(index, of, _)| (of == group).then_some(index))
        .max();
    match newest {
        Some(index) if index > applied => eyre::bail!(
            "{} holds a {subject} backup at index {index}, newer than what this node has applied \
             ({applied}): if it is still catching up, it backs up once it did; if the directory \
             is from before the cluster was restored, give this node a new one",
            dir.display()
        ),
        _ => Ok(()),
    }
}

/// Keep K_c in `dir`, checked with [`check_ours`], wrapped under `storage_key`, the K_r of
/// `release`, once per release, and open the copy kept. Answers whether it wrote one.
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
    let kept = read_at_most(&file, MAX_KEY_FILE_BYTES)
        .map_err(|e| naming(&file, &e))?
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

/// Opens the plain file at `path`: a pipe there would keep whoever reads it waiting.
#[expect(clippy::disallowed_methods, reason = "opened to read")]
pub(crate) fn open_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut options = std::fs::File::options();
    let file = match brought_back::open(path) {
        Some(opened) => opened?.into(),
        None => (options.read(true).custom_flags(libc::O_NONBLOCK)).open(path)?,
    };
    if !file.metadata()?.is_file() {
        let kind = std::io::ErrorKind::InvalidInput;
        return Err(std::io::Error::new(kind, "it is not a plain file"));
    }
    Ok(file)
}

/// The bytes of the file at `path`, `None` when it holds more than `max`.
fn read_at_most(path: &Path, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let _n = open_file(path)?.take(max + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max).then_some(bytes))
}

/// `e`, met at `path`, with the path in its text.
fn naming(path: &Path, e: &std::io::Error) -> std::io::Error {
    std::io::Error::new(e.kind(), format!("{}: {e}", path.display()))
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
        let Some(bytes) = read_at_most(&entry.path(), MAX_KEY_FILE_BYTES)
            .map_err(|e| naming(&entry.path(), &e))?
        else {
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
pub(crate) fn put_file(dir: &Path, name: &str, bytes: &[u8]) -> eyre::Result<()> {
    put_file_written(dir, name, bytes, None)
}

/// [`put_file`], and where `at` is given the file says that it was last written then.
fn put_file_written(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    at: Option<SystemTime>,
) -> eyre::Result<()> {
    let tmp = aside(dir, name);
    let put =
        put_aside(dir, name, bytes, at).and_then(|()| Ok(std::fs::rename(&tmp, dir.join(name))?));
    gone_if_failed(put, &tmp)?;
    sync_dir(dir)
}

/// Removes `tmp` where `put` failed: the next try may take another name.
fn gone_if_failed(put: eyre::Result<()>, tmp: &Path) -> eyre::Result<()> {
    if put.is_err() {
        let _gone = std::fs::remove_file(tmp);
    }
    put
}

/// Where `name` of `dir` lies until it gets its name.
fn aside(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!(".{name}.tmp"))
}

/// Writes `bytes`, durable, to where `name` waits for its name.
#[expect(
    clippy::disallowed_methods,
    reason = "its callers hold these bytes in memory: a manifest, a key, one segment"
)]
fn put_aside(dir: &Path, name: &str, bytes: &[u8], at: Option<SystemTime>) -> eyre::Result<()> {
    let tmp = aside(dir, name);
    std::fs::write(&tmp, bytes)?;
    let file = std::fs::File::options().write(true).open(&tmp)?;
    if let Some(at) = at {
        file.set_modified(at)?;
    }
    Ok(file.sync_all()?)
}

/// The names in `dir`, none when nothing is at `dir`.
///
/// # Errors
/// It does not list whole: a name left out would pass for a file that is gone.
pub(crate) fn names(dir: &Path) -> std::io::Result<Vec<String>> {
    use std::io::ErrorKind::NotFound;
    use std::os::unix::ffi::OsStrExt as _;

    match brought_back::open(dir) {
        None => {}
        Some(Err(e)) if e.kind() == NotFound => return Ok(Vec::new()),
        Some(opened) => {
            let entries = rustix::fs::Dir::new(opened?)?;
            let name = |name: &std::ffi::CStr| OsStr::from_bytes(name.to_bytes()).to_owned();
            let mut all = whole(entries.map(|e| Ok(name(e?.file_name()))))?;
            all.retain(|name| !matches!(name.as_str(), "." | ".."));
            return Ok(all);
        }
    }
    match std::fs::read_dir(dir) {
        // A link that leads nowhere is not a directory that was never made.
        Err(e) if e.kind() == NotFound && dir.symlink_metadata().is_err() => Ok(Vec::new()),
        entries => whole(entries?.map(|e| Ok(e?.file_name()))),
    }
}

/// Those of [`names`] that can be an app's id: a disk mounted at `dir` has a `lost+found`, which
/// only root reads.
pub(crate) fn app_names(dir: &Path) -> std::io::Result<Vec<String>> {
    let of_id = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    let mut all = names(dir)?;
    all.retain(|name| name.bytes().all(of_id));
    Ok(all)
}

/// The names of `entries` that are text, as every name written here is; an error if one of them is.
fn whole(
    entries: impl IntoIterator<Item = std::io::Result<OsString>>,
) -> std::io::Result<Vec<String>> {
    (entries.into_iter())
        .filter_map(|name| name.map(|n| n.into_string().ok()).transpose())
        .collect()
}

/// Make the names in `dir` (a file renamed or written into it) durable: a
/// rename reaches the disk with the directory, not with the file.
pub(crate) fn sync_dir(dir: &Path) -> eyre::Result<()> {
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
        let bytes = read_at_most(&entry.path(), MAX_CODE_FILE_BYTES)
            .map_err(|e| naming(&entry.path(), &e))?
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

/// SHA-256 of a file, hex, read in pieces.
pub fn file_sha256(path: &Path) -> eyre::Result<String> {
    sha256_of(open_file(path)?)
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

/// [`write()`] a backup of `rows` alone, `(key, value)`. Answers its name.
///
/// # Errors
/// As [`write()`].
pub fn write_rows(
    dir: &Path,
    cluster_key: &[u8; 32],
    rows: &[(Vec<u8>, Vec<u8>)],
    manifest: &Manifest,
) -> eyre::Result<String> {
    let (id, group) = (&manifest.snapshot_id, manifest.group);
    let at = dir.join(&manifest.app);
    std::fs::create_dir_all(&at)?;
    let rows_at = at.join(format!(".{id}.rows.tmp"));
    let wrote = calimero_log::write_snapshot_file(cluster_key, group, id, &rows_at, rows)
        .and_then(|()| write(dir, cluster_key, &rows_at, manifest));
    let removed = std::fs::remove_file(&rows_at);
    let _wrote = wrote?;
    removed?;
    Ok(file_name(
        manifest.index,
        group,
        &stored_id(&manifest.app, id),
    ))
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
        let good = match opens_whole(&path, cluster_key, &manifest.app, &name, false) {
            Ok(there) => there.is_some(),
            // Not damaged: a later release reads it.
            Err(e) => matches!(e.downcast_ref(), Some(BackupError::UnknownFormat { .. })),
        };
        if good {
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
    let tmp = aside(&path, &name);
    let mut put = || -> eyre::Result<()> {
        if manifest.app == SYSTEM {
            let mut from = std::fs::File::open(snapshot)?;
            let _bytes = std::io::copy(&mut from, &mut SteadyFile::create(&tmp)?)?;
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
        let sealed = seal_manifest(cluster_key, &name, &manifest)?;
        put_file(&path, &format!("{name}{MANIFEST_SUFFIX}"), &sealed)?;
        Ok(std::fs::rename(&tmp, &out)?)
    };
    gone_if_failed(put(), &tmp)?;
    #[cfg(feature = "testing")]
    crate::testing::backup_renamed(dir)?;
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
pub(crate) mod tests;
