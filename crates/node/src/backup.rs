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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use calimero_log::state_copy::COPY_FORMAT;
use calimero_log::store::Sealer;
use ring::hmac;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::component::parse_hex32;

pub mod build;
pub mod chain;
pub mod copy;
pub mod pack;
pub(crate) mod uploads;

use uploads::{lets_go, Uploads};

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
    /// Of an app whose entries are backed up: `index` and `written_at` are its last piece's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pieces: Option<PiecesBackup>,
}

/// What stands beside the pieces of an app's entries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiecesBackup {
    /// The index of the newest state a majority of the voters had.
    pub proven: Option<u64>,
    /// The index of the node's newest full copy, and when it was written, Unix seconds.
    pub copy: Option<u64>,
    pub copy_written_at: Option<u64>,
}

/// Why a group's newest backup is not good ([`GroupBackup::reason`]).
pub(crate) mod reason {
    pub(crate) const FAILED: &str = "failed"; // the pass could not back the group up
    pub(crate) const STOPPED: &str = "stopped"; // the group's Raft core is stopped on this node
    pub(crate) const BEHIND: &str = "behind"; // backed up, though no leader confirmed it as current
    pub(crate) const UNREADABLE: &str = "unreadable"; // it, its manifest or the note beside it does not read
    pub(crate) const FILES: &str = "files"; // some of its files' bytes are not in the directory
    pub(crate) const UNCLEAR: &str = "unclear"; // log indexes and times name different files
    pub(crate) const KEY_COPY: &str = "keyCopy"; // the cluster key's copy does not open
    pub(crate) const GAP: &str = "gap"; // entries are in no pack, and no full copy is after them
    pub(crate) const DIFFERS: &str = "differs"; // the replicas have different states
    pub(crate) const NOT_PROVEN: &str = "notProven"; // no majority confirmed a state for too long
    pub(crate) const LOW_DISK: &str = "lowDisk"; // the disk is nearly full, so none is written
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
    /// Whether it is an app's group, whose complete backup holds an app's state.
    app: bool,
    pub(crate) found: GroupBackup,
    /// The newest backup as it last opened: while its files are unchanged they are not read again.
    opened: Option<Opened>,
    /// The newest backup's file, when it does not open.
    pub(crate) damaged: Option<String>,
    /// Its directory when it was last listed, and when that was.
    listed: Option<(Directory, Instant)>,
    seen: Seen,
    /// When the oldest and the latest backup of the subject were written; `None`: one of them does
    /// not say.
    written: Option<Span>,
    /// Whether this pass looked at the directory again ([`Self::stands`]).
    pub(crate) relisted: bool,
    /// Whether [`Self::prune_segments`] may delete in this pass: every note of what waits read.
    pub(crate) may_prune: bool,
    /// Whether it did its work since the directory changed: no segment the newest backup lists is
    /// noted as unlisted then.
    pruned: bool,
    /// Older backups [`Self::drop_uploaded`] read last, so that it reads none again unchanged.
    read_before: Vec<Opened>,
}

/// What reading a backup whole found.
#[derive(Clone, Debug)]
struct Opened {
    /// The file and its manifest.
    files: [Option<FileStamp>; 2],
    /// The segments of the files its state lists.
    segments: Arc<[SegmentHash]>,
}

impl CheckedGroup {
    /// The backup of an app whose entries are in packs, whose state lists `segments`.
    pub(crate) fn of_pieces(
        group: u64,
        found: GroupBackup,
        segments: Arc<[SegmentHash]>,
        last: Option<&Self>,
    ) -> Self {
        let same =
            |l: &Self| l.opened.is_some() && l.group == group && l.found.index == found.index;
        Self {
            group,
            app: true,
            relisted: !last.is_some_and(same),
            opened: Some(Opened {
                files: [None, None],
                segments,
            }),
            found,
            ..Self::default()
        }
    }

    /// Whether it was judged by the app's whole states, and not by its pieces.
    pub(crate) fn is_of_states(&self) -> bool {
        let opened = self.opened.as_ref();
        opened.is_none_or(|o| o.files[0].is_some())
    }

    /// Has no segment dropped: a pack may list one that no whole state does.
    pub(crate) fn keep_segments(&mut self) {
        self.written = None;
    }

    /// The newest backup's segments and when it was written, once it opened.
    pub(crate) fn segments(&self) -> Option<(&Arc<[SegmentHash]>, u64)> {
        let opened = self.opened.as_ref()?;
        Some((&opened.segments, self.found.written_at?))
    }

    /// [`Self::segments`] where none of them is noted as unlisted.
    pub(crate) fn segments_noted(&self) -> Option<&Arc<[SegmentHash]>> {
        let (segments, _) = self.segments()?;
        self.pruned.then_some(segments)
    }

    /// When the oldest backup of the subject was written, if every one says.
    pub(crate) fn oldest(&self) -> Option<u64> {
        self.written.map(|(oldest, _)| oldest)
    }

    /// Whether `dir` holds a backup of `subject`'s `group` this check did not find: also where it
    /// does not list. A `last` that found none of that group counts every one.
    pub(crate) fn is_followed(last: Option<&Self>, dir: &Path, subject: &str, group: u64) -> bool {
        let known = last.filter(|l| l.group == group);
        let after = known.and_then(|l| l.found.index);
        names(&dir.join(subject)).map_or(true, |all| {
            (all.iter().filter_map(|n| parse_name(n)))
                .any(|(index, of, _)| of == group && Some(index) > after)
        })
    }

    /// Not good while the note of what waits for the subject's backups does not read.
    pub(crate) fn has_an_unread_note(&mut self) {
        if self.found.good {
            self.found.good = false;
            self.found.reason = Some(reason::UNREADABLE.to_owned());
        }
    }

    /// Has the next pass read the newest backup again, and with it look for the segments it lists.
    pub(crate) fn read_again(&mut self) {
        self.opened = None;
    }

    /// Not good while some of the newest backup's segments are among those `waiting` to be copied,
    /// and good again once none is.
    pub(crate) fn lacks_files(&mut self, waiting: Option<&Waiting>) {
        // Without them it is not known what it lacks.
        let Some((segments, _)) = self.segments() else {
            return;
        };
        let waits = |h: &SegmentHash| waiting.is_some_and(|w| w.segments.contains_key(h));
        let lacks = segments.iter().any(waits);
        let lacked = self.found.reason.as_deref() == Some(reason::FILES);
        if lacks && self.found.good {
            self.found.good = false;
            self.found.reason = Some(reason::FILES.to_owned());
        } else if lacked && !lacks {
            self.found.good = true;
            self.found.reason = None;
        }
    }

    /// Drop the segments of `subject` in `dir` that no backup there lists and that, with an
    /// uploader, are uploaded; none unless [`Self::may_prune`]. After an error the next
    /// pass looks at the directory again, and with it does this again.
    pub(crate) fn prune_segments(
        &mut self,
        dir: &Path,
        subject: &str,
        file_key: &[u8; 32],
        uploads: Option<&Uploads>,
    ) -> eyre::Result<()> {
        let Some((segments, _)) = self.segments().filter(|_| self.may_prune) else {
            return Ok(());
        };
        let listed: HashSet<_> = (segments.iter())
            .map(|h| segment_tag(file_key, &h.to_string()))
            .collect();
        let listed = |name: &str| parse_hex32(name).is_some_and(|tag| listed.contains(&tag));
        let at = dir.join(subject).join(SEGMENTS);
        let pruned = prune_segments(&at, listed, self.written, uploads);
        self.pruned = pruned.is_ok();
        if pruned.is_err() {
            self.listed = None;
        }
        pruned
    }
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
        self.opened
            .as_ref()
            .is_some_and(|o| o.files.iter().all(same))
    }
}

/// What a pass did with a group it covered, for [`check_newest`].
#[derive(Clone, Debug)]
pub(crate) struct Covered {
    pub(crate) subject: String,
    pub(crate) group: u64,
    /// Whether it is an app's, so its state may list files.
    pub(crate) app: bool,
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

/// Where the bytes of an app's files are kept, in the app's directory beside its backups: one
/// file per segment, named by [`segment_name`].
pub const SEGMENTS: &str = "segments";

/// The segments no longer in the newest backup, each with when that backup was written.
const UNLISTED: &str = ".unlisted";

/// The segments a backup lists and [`SEGMENTS`] lacks ([`Waiting`]), sealed: it names their hashes.
const WAITING: &str = ".waiting";

/// A segment's hash, hex where it is written: an app may list 100,000, and a pass holds them all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct SegmentHash([u8; 32]);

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
    fn marks(&self, written_at: u64) -> bool {
        (self.segments.values().chain(&self.lost))
            .any(|(a, b)| (*a.min(b)..=*a.max(b)).contains(&written_at)) // a clock may go back
    }
}

/// A kept list of [`UNLISTED`] or [`WAITING`] segments is never larger.
const MAX_NOTE_BYTES: u64 = 64 * 1024 * 1024;

/// A kept segment file is never larger: a segment, sealed.
const MAX_SEGMENT_FILE_BYTES: u64 = crate::files::SEGMENT_BYTES as u64
    + (crate::files::SEGMENT_BYTES.div_ceil(crate::files::CHUNK_BYTES) * crate::files::TAG_BYTES)
        as u64;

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
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut subjects = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let own = !matches!(name.as_str(), KEYS | CODE)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if own && entry.path().is_dir() {
            subjects.push(name);
        }
    }
    Ok(subjects)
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
pub(crate) fn open_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut options = std::fs::File::options();
    let file = (options.read(true).custom_flags(libc::O_NONBLOCK)).open(path)?;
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
fn put_file(dir: &Path, name: &str, bytes: &[u8]) -> eyre::Result<()> {
    put_file_written(dir, name, bytes, None)
}

/// [`put_file`], and where `at` is given the file says that it was last written then.
fn put_file_written(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    at: Option<SystemTime>,
) -> eyre::Result<()> {
    put_aside(dir, name, bytes, at)?;
    std::fs::rename(aside(dir, name), dir.join(name))?;
    sync_dir(dir)
}

/// Where `name` of `dir` lies until it gets its name.
fn aside(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!(".{name}.tmp"))
}

/// Writes `bytes`, durable, to where `name` waits for its name.
fn put_aside(dir: &Path, name: &str, bytes: &[u8], at: Option<SystemTime>) -> eyre::Result<()> {
    let tmp = aside(dir, name);
    std::fs::write(&tmp, bytes)?;
    let file = std::fs::File::options().write(true).open(&tmp)?;
    if let Some(at) = at {
        file.set_modified(at)?;
    }
    Ok(file.sync_all()?)
}

/// The name segment `hash` of an app's files is kept under: a MAC of the hash under the app's file
/// key.
#[must_use]
pub fn segment_name(file_key: &[u8; 32], hash: &str) -> String {
    hex::encode(segment_tag(file_key, hash))
}

fn segment_tag(file_key: &[u8; 32], hash: &str) -> [u8; 32] {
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
fn read_note(at: &Path, name: &str) -> std::io::Result<Option<Option<Vec<u8>>>> {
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
fn prune_segments(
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
fn holds_no_backup(listed: std::io::Result<Vec<String>>) -> std::io::Result<bool> {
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

/// The backups of `app_id` in `dir` a restore refused for `refused` may take instead, the best
/// first: the next ones written after it, then the ones before it, and last those [`Waiting`]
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

/// The names in `dir`, none when nothing is at `dir`.
///
/// # Errors
/// It does not list whole: a name left out would pass for a file that is gone.
pub(crate) fn names(dir: &Path) -> std::io::Result<Vec<String>> {
    match std::fs::read_dir(dir) {
        // A link that leads nowhere is not a directory that was never made.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir.symlink_metadata().is_err() => {
            Ok(Vec::new())
        }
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
/// manifests that opened before said; answers it as it is now, and when the oldest and the latest
/// backup of any group were written (`None`: one does not say).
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
                Err(e @ BackupError::UnknownFormat { .. }) if wanted => return (now, None, Err(e)),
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
fn backup_names(at: &Path) -> std::io::Result<BTreeSet<String>> {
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
        let same = CheckedGroup {
            relisted: false,
            may_prune: false,
            ..last.clone()
        };
        return same.judge(covered.fault.or(elsewhere.then_some(reason::UNCLEAR)));
    }
    let none = Seen::new();
    let (seen, written, newest) = newest(
        dir,
        cluster_key,
        subject,
        |g, _| g == group,
        last.map_or(&none, |l| &l.seen),
        true,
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
            let segments = match last.and_then(|l| l.opened.as_ref()) {
                Some(before) if before.files == files => Some(before.segments.clone()),
                _ => opens_whole(&at, cluster_key, subject, &c.name, covered.app)
                    .ok()
                    .flatten(),
            };
            let opens = segments.is_some();
            opened = segments.map(|segments| Opened { files, segments });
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
        app: covered.app,
        found,
        opened,
        damaged,
        listed,
        seen,
        written,
        relisted: true,
        may_prune: false,
        pruned: false,
        read_before: last.map_or_else(Vec::new, |l| l.read_before.clone()),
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
    let sealed = seal_manifest(cluster_key, &name, &manifest)?;
    put_file(&path, &format!("{name}{MANIFEST_SUFFIX}"), &sealed)?;
    std::fs::rename(&tmp, &out)?;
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
pub(crate) mod tests {
    use super::*;
    use crate::log_safe::tests::logged;

    pub(crate) fn hash_of(segment: &str) -> SegmentHash {
        SegmentHash(tag(&[0; 32], segment))
    }

    /// For a search that every backup counts in.
    const ANY: fn(u64, &str) -> bool = |_, _| true;

    /// The logs of a cluster never founded again name this id: another would lose them.
    #[test]
    fn the_first_foundings_id_is_made_from_the_cluster_key() {
        assert_eq!(first_founding(&[7; 32]), "aaec6e7c4048158df57a87398f9692b6");
    }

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
    fn only_a_damaged_backup_is_written_again_and_from_a_snapshot_that_opens() {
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

        // One of a later format is not damaged, though this release does not open it.
        let mut later = m.clone();
        later.format = FORMAT + 1;
        let sealed = seal_manifest(&key, &name, &later).unwrap();
        let beside = manifest_path(&dir.path().join(SYSTEM), &name);
        std::fs::write(&beside, &sealed).unwrap();
        std::fs::write(&copy, "of a later release").unwrap();
        assert!(!write(dir.path(), &key, &snap, &m).unwrap());
        assert_eq!(std::fs::read(&copy).unwrap(), b"of a later release");
        assert_eq!(std::fs::read(&beside).unwrap(), sealed);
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
    fn a_backup_that_cannot_be_looked_for_is_not_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"no directory").unwrap();
        let look = |app| find_unread(dir.path(), &[1; 32], app, "00000000000000000003.7.3-1.snap");
        assert!(matches!(look("a"), Err(BackupError::Bad(_))));
        assert!(matches!(look("b"), Err(BackupError::NotFound(_))));
    }

    #[test]
    fn a_backup_stopped_at_its_manifest_is_not_there_yet() {
        let key = [7; 32];
        let live = file_name(42, 3, "42-1-abc");
        let name = stored_name("app", &live);
        let dir = tempfile::tempdir().unwrap();
        let snap = dir.path().join("source.snap");
        let m = manifest("app", &live);
        calimero_log::write_snapshot_file(&key, m.group, &m.snapshot_id, &snap, &plain_rows())
            .unwrap();
        let at = dir.path().join("app");
        // The manifest cannot be written: the pass stops where a crash would.
        let blocked = at.join(format!(".{name}{MANIFEST_SUFFIX}.tmp"));
        std::fs::create_dir_all(&blocked).unwrap();
        let _stopped = write(dir.path(), &key, &snap, &m).unwrap_err();
        assert!(!at.join(&name).exists());

        std::fs::remove_dir(&blocked).unwrap();
        assert!(write(dir.path(), &key, &snap, &m).unwrap());
        let _found = find_newest(dir.path(), &key, "app", ANY).unwrap();
    }

    #[test]
    fn a_backup_of_a_later_format_is_not_written_again() {
        let key = [7; 32];
        let live = file_name(42, 3, "42-1-abc");
        let name = stored_name("app", &live);
        let dir = backed_up(&key, "app", &live);
        let at = dir.path().join("app");
        let mut later = read_manifest(&at, &key, "app", &name).unwrap().unwrap();
        later.format = FORMAT + 1;
        let sealed = seal_manifest(&key, &name, &later).unwrap();
        std::fs::write(manifest_path(&at, &name), &sealed).unwrap();
        let snap = dir.path().join("source.snap");
        assert!(!write(dir.path(), &key, &snap, &manifest("app", &live)).unwrap());
        assert_eq!(std::fs::read(manifest_path(&at, &name)).unwrap(), sealed);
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
    fn a_refused_restore_is_offered_the_next_backup_not_marked_then_the_last_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let key = [7; 32];
        let add = |at: u64, group| add_backup(dir.path(), "app", at, group, at * 10);
        let names: Vec<String> = (1..=6).map(|at| add(at, 3)).collect();
        let _other_group = add(7, 4);
        let waiting = Waiting {
            segments: [(hash_of("late"), (30, 30))].into(),
            lost: [(40, 50)].into(),
        };
        note_waiting(dir.path(), &key, "app", &waiting).unwrap();
        assert_eq!(waiting_of(dir.path(), &key, "app").unwrap(), Some(waiting));
        let refused = find(dir.path(), &key, "app", &names[3]).unwrap();
        let offered = instead_of(dir.path(), &key, "app", &refused);
        let whole = [5, 1, 0, 4, 2].map(|n| names[n].clone());
        assert_eq!(offered, whole);
        let mut built = refused.clone();
        built.name = file_name(4, 3, "4-1-built");
        let beside = [5, 1, 0, 4, 3, 2].map(|n| names[n].clone());
        assert_eq!(instead_of(dir.path(), &key, "app", &built), beside);

        // The last one is of a later release, and is named, not passed over.
        let unread = || unread_after(dir.path(), &key, "app", &refused);
        assert_eq!(unread(), Vec::<String>::new());
        let at = dir.path().join("app");
        let mut later = read_manifest(&at, &key, "app", &names[5]).unwrap().unwrap();
        later.format = FORMAT + 1;
        let sealed = seal_manifest(&key, &names[5], &later).unwrap();
        std::fs::write(manifest_path(&at, &names[5]), sealed).unwrap();
        assert_eq!(instead_of(dir.path(), &key, "app", &refused), whole[1..]);
        assert_eq!(unread(), names[5..]);
        note_waiting(dir.path(), &key, "app", &Waiting::default()).unwrap();
        assert!(all_waiting(dir.path(), &key).unwrap().0.is_empty());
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
    fn a_kept_segment_opens_only_as_that_segment_and_its_name_is_not_its_hash() {
        let dir = tempfile::tempdir().unwrap();
        let key = file_key(&[7; 32], "app");
        let bytes = b"the bytes of a file".to_vec();
        let hash = hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes));
        keep_segment(dir.path(), "app", &key, &hash, &bytes, None).unwrap();
        let name = segment_name(&key, &hash);
        let kept = kept_segments(dir.path(), "app").unwrap();
        assert_eq!(kept, [name.clone()].into());
        assert_ne!(name, hash);
        assert_ne!(name, segment_name(&file_key(&[7; 32], "other"), &hash));
        // Known answer: every node of every release must find it under this name.
        assert_eq!(
            segment_name(&[7; 32], "00ff"),
            "bc8db88357d634277ba61a3d0a949c421f251563137a1f2cb4dfb23a626bdd6b"
        );

        let at = dir.path().join("app");
        assert_eq!(kept_segment(&at, &key, &hash).unwrap(), bytes);
        let file = at.join(SEGMENTS).join(&name);
        let mut sealed = std::fs::read(&file).unwrap();
        assert!(!sealed.windows(5).any(|w| w == b"bytes"), "sealed on disk");
        keep_segment(dir.path(), "app", &key, &hash, &bytes, None).unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            sealed,
            "the same on every node"
        );
        sealed[3] ^= 1;
        std::fs::write(&file, &sealed).unwrap();
        assert_eq!(kept_segment(&at, &key, &hash), None, "altered");
        assert_eq!(kept_segment(&at, &key, "00ff"), None, "not there");
    }

    #[test]
    fn the_largest_segment_fits_its_limit() {
        let bytes = vec![0; crate::files::SEGMENT_BYTES];
        let sealed = crate::node::recovery_disk::seal_segment(&[7; 32], "00ff", &bytes).unwrap();
        assert_eq!(sealed.len() as u64, MAX_SEGMENT_FILE_BYTES);
    }

    #[test]
    fn a_segment_goes_once_no_kept_backup_may_list_it() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        for name in ["kept", "dropped"] {
            std::fs::write(at.join(name), b"x").unwrap();
        }
        let left = || {
            let mut left = names(at).unwrap();
            left.retain(|n| !n.starts_with('.'));
            left.sort();
            left
        };
        let is_listed = |name: &str| name == "kept";
        // The backup written at 200 is the first without it; the one at 100 lists it.
        prune_segments(at, is_listed, Some((100, 200)), None).unwrap();
        assert_eq!(left(), ["dropped", "kept"]);
        // Later passes still count from the first backup without it.
        prune_segments(at, is_listed, Some((200, 300)), None).unwrap();
        assert_eq!(left(), ["dropped", "kept"]);
        // One backup does not say when it was written: nothing goes.
        prune_segments(at, is_listed, None, None).unwrap();
        assert_eq!(left(), ["dropped", "kept"]);
        prune_segments(at, is_listed, Some((201, 400)), None).unwrap();
        assert_eq!(left(), ["kept"]);

        // Listed again meanwhile, it counts from anew.
        std::fs::write(at.join("back"), b"x").unwrap();
        prune_segments(at, is_listed, Some((500, 500)), None).unwrap();
        let both = |name: &str| ["kept", "back"].contains(&name);
        prune_segments(at, both, Some((500, 600)), None).unwrap();
        prune_segments(at, is_listed, Some((600, 700)), None).unwrap();
        assert_eq!(left(), ["back", "kept"]);
    }

    #[test]
    fn with_an_uploader_a_segment_no_backup_lists_goes_only_once_it_is_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        std::fs::write(at.join("dropped"), b"x").unwrap();
        std::fs::write(at.join("kept"), b"x").unwrap();
        let listed = |name: &str| name == "kept";
        let left = |written, uploads| {
            prune_segments(at, listed, Some(written), Some(&Uploads::of(uploads))).unwrap();
            let mut left = names(at).unwrap();
            left.retain(|n| !n.starts_with('.'));
            left.len()
        };
        let all = Ok(u64::MAX);
        assert_eq!(left((100, 200), all), 2, "a kept backup may list it");
        assert_eq!(left((201, 400), Err("tooOld")), 2);
        assert_eq!(left((201, 400), Ok(1)), 2);
        assert_eq!(
            left((201, 400), all),
            1,
            "noted since the first backup without it"
        );
        assert!(at.join("kept").exists());
    }

    #[test]
    fn with_an_uploader_an_app_without_a_backup_keeps_its_segments_until_all_are_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        for c in ["a", "b"] {
            keep_segment(dir.path(), "app", &[1; 32], &c.repeat(64), b"x", None).unwrap();
        }
        let drop = |parts| {
            drop_orphans(dir.path(), "app", Duration::ZERO, Some(&Uploads::of(parts))).unwrap()
        };
        let later = dir.path().join("app").join(SEGMENTS);
        let later = later.join(segment_name(&[1; 32], &"b".repeat(64)));
        let hour = SystemTime::now() + Duration::from_secs(3600);
        let file = std::fs::File::options().write(true).open(later).unwrap();
        file.set_modified(hour).unwrap();
        let after = |secs| Ok(crate::types::now_secs() + secs);
        assert!(!drop(Err("tooOld")));
        assert!(!drop(after(1800)), "one is not uploaded");
        assert_eq!(kept_segments(dir.path(), "app").unwrap().len(), 2);
        assert!(drop(after(7200)));
    }

    #[test]
    fn segments_go_with_the_last_backup_of_an_app_once_nothing_changes_there() {
        let dir = tempfile::tempdir().unwrap();
        let name = add_backup(dir.path(), "app", 1, 3, 10);
        keep_segment(dir.path(), "app", &[1; 32], &"a".repeat(64), b"x", None).unwrap();
        let drop_after =
            |age| drop_orphans(dir.path(), "app", Duration::from_secs(age), None).unwrap();
        assert!(!drop_after(0), "a backup is beside them");
        let at = dir.path().join("app");
        std::fs::remove_file(manifest_path(&at, &name)).unwrap();
        assert!(!drop_after(0), "a backup without its manifest");
        std::fs::remove_file(at.join(&name)).unwrap();
        assert!(!drop_after(60), "one was there a moment ago");
        assert!(drop_after(0));
        assert!(!at.join(SEGMENTS).exists());
        assert!(!drop_after(0), "nothing is left to do");
    }

    #[cfg(unix)]
    #[test]
    fn a_note_that_does_not_read_is_told_and_lost_and_found_is_no_app() {
        use std::os::unix::fs::PermissionsExt as _;

        let (dir, key) = (tempfile::tempdir().unwrap(), [7; 32]);
        let waiting = Waiting {
            lost: [(1, 1)].into(),
            ..Waiting::default()
        };
        note_waiting(dir.path(), &key, "app", &waiting).unwrap();
        std::fs::create_dir_all(dir.path().join("unread").join(SEGMENTS).join(WAITING)).unwrap();
        let found = dir.path().join("lost+found");
        std::fs::create_dir(&found).unwrap();
        let mode =
            |m| std::fs::set_permissions(&found, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o000); // proves nothing as root, who reads it all the same
        let read = all_waiting(dir.path(), &key);
        mode(0o700);
        let (all, unread) = read.unwrap();
        assert_eq!(all, [("app".to_owned(), waiting)].into());
        assert_eq!(unread, ["unread".to_owned()].into());
        let e = waiting_of(dir.path(), &key, "unread").unwrap_err();
        assert!(e.to_string().contains("unread/segments/.waiting"), "{e}");
    }

    #[test]
    fn what_waited_before_a_note_read_is_added_to_it() {
        let waits = |first: u64, last: u64, lost: u64| Waiting {
            segments: [
                (hash_of("both"), (first, last)),
                (hash_of(&first.to_string()), (first, last)),
            ]
            .into(),
            lost: [(lost, lost)].into(),
        };
        let mut noted = waits(10, 20, 1);
        noted.add(waits(15, 30, 2));
        let spans = [("both", (10, 30)), ("10", (10, 20)), ("15", (15, 30))];
        assert_eq!(noted.segments, spans.map(|(h, s)| (hash_of(h), s)).into());
        assert_eq!(noted.lost, [(1, 1), (2, 2)].into());
    }

    #[test]
    fn a_directory_that_does_not_list_whole_is_not_one_without_backups() {
        let error = || std::io::Error::from(std::io::ErrorKind::Interrupted);
        assert!(whole([Ok(SEGMENTS.into()), Err(error())]).is_err());
        assert!(holds_no_backup(Err(error())).is_err());
        assert!(holds_no_backup(whole([Ok(SEGMENTS.into()), Ok(UNLISTED.into())])).unwrap());
        assert!(!holds_no_backup(whole([Ok("1.3.a.snap".into())])).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn segments_beside_a_backup_stay_while_the_directory_does_not_list() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let _name = add_backup(dir.path(), "app", 1, 3, 10);
        keep_segment(dir.path(), "app", &[1; 32], &"a".repeat(64), b"x", None).unwrap();
        let at = dir.path().join("app");
        let mode = |m| std::fs::set_permissions(&at, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o300);
        let _dropped = drop_orphans(dir.path(), "app", Duration::ZERO, None);
        mode(0o700);
        assert_eq!(kept_segments(dir.path(), "app").unwrap().len(), 1);
    }

    #[test]
    fn a_segment_stays_for_a_backup_written_before_the_clock_went_back() {
        let dir = tempfile::tempdir().unwrap();
        let key = file_key(&[7; 32], "app");
        keep_segment(dir.path(), "app", &key, &"a".repeat(64), b"x", None).unwrap();
        let _lists_it = add_backup(dir.path(), "app", 50, 3, 1000);
        let first = add_backup(dir.path(), "app", 1, 4, 450);
        let pass = |index| {
            let covered = Covered {
                app: true,
                subject: "app".to_owned(),
                group: 4,
                index: Some(index),
                fault: None,
            };
            let mut checked = check_newest(dir.path(), &[7; 32], &covered, None);
            assert!(checked.found.good);
            checked.may_prune = true;
            checked
                .prune_segments(dir.path(), "app", &key, None)
                .unwrap();
        };
        pass(1);
        let _later = add_backup(dir.path(), "app", 2, 4, 460);
        for file in [
            dir.path().join("app").join(&first),
            manifest_path(&dir.path().join("app"), &first),
        ] {
            std::fs::remove_file(file).unwrap();
        }
        pass(2);
        let kept = kept_segments(dir.path(), "app").unwrap();
        assert!(kept.contains(&segment_name(&key, &"a".repeat(64))));
    }

    /// What an earlier note says of a segment is in question until a clean-up looked at it.
    #[test]
    fn what_the_newest_lists_counts_as_noted_only_after_a_clean_up() {
        let dir = tempfile::tempdir().unwrap();
        let key = file_key(&[7; 32], "app");
        keep_segment(dir.path(), "app", &key, &"a".repeat(64), b"x", None).unwrap();
        let _name = add_backup(dir.path(), "app", 1, 3, 10);
        let covered = Covered {
            app: true,
            subject: "app".to_owned(),
            group: 3,
            index: Some(1),
            fault: None,
        };
        let mut checked = check_newest(dir.path(), &[7; 32], &covered, None);
        let prunes = |checked: &mut CheckedGroup, may| {
            checked.may_prune = may;
            let _pruned = checked.prune_segments(dir.path(), "app", &key, None);
            (
                checked.segments().is_some(),
                checked.segments_noted().is_some(),
            )
        };
        assert_eq!(prunes(&mut checked, false), (true, false));
        assert_eq!(prunes(&mut checked, true), (true, true));
        let last = checked.clone();
        let _later = add_backup(dir.path(), "app", 2, 3, 20);
        let covered = Covered {
            index: Some(2),
            ..covered
        };
        let mut again = check_newest(dir.path(), &[7; 32], &covered, Some(&last));
        assert_eq!(prunes(&mut again, false), (true, false));
    }

    #[test]
    fn a_backup_that_opened_is_not_read_again_where_its_segments_do_not_list() {
        let (dir, key) = (tempfile::tempdir().unwrap(), file_key(&[7; 32], "app"));
        let _name = add_backup(dir.path(), "app", 1, 4, 450);
        std::fs::write(dir.path().join("app").join(SEGMENTS), b"no directory").unwrap();
        let covered = Covered {
            app: true,
            subject: "app".to_owned(),
            group: 4,
            index: Some(1),
            fault: None,
        };
        let mut first = check_newest(dir.path(), &[7; 32], &covered, None);
        // As a pass finds a directory that did not change lately.
        let now = SystemTime::now() + SETTLED * 2;
        first.listed =
            Directory::settled(&dir.path().join("app"), now).map(|d| (d, Instant::now()));
        assert!(first.stands(4, first.listed.as_ref()));
        first.may_prune = true;
        assert!(first.prune_segments(dir.path(), "app", &key, None).is_err());
        let next = check_newest(dir.path(), &[7; 32], &covered, Some(&first));
        assert!(next.relisted, "the clean-up is tried again");
        let read = |c: &CheckedGroup| Arc::clone(c.segments().unwrap().0);
        assert!(Arc::ptr_eq(&read(&first), &read(&next)));
    }

    #[test]
    fn a_backup_after_the_last_check_is_told_from_the_ones_before() {
        let dir = tempfile::tempdir().unwrap();
        let last = CheckedGroup {
            group: 3,
            found: GroupBackup {
                index: Some(5),
                ..GroupBackup::default()
            },
            ..CheckedGroup::default()
        };
        let followed = |group| CheckedGroup::is_followed(Some(&last), dir.path(), "app", group);
        assert!(!followed(3), "no directory");
        let _known = add_backup(dir.path(), "app", 5, 3, 10);
        assert!(!followed(3) && !followed(4));
        let _new = add_backup(dir.path(), "app", 6, 3, 20);
        assert!(followed(3) && !followed(4));
        let _moved = add_backup(dir.path(), "app", 1, 4, 30);
        assert!(followed(4), "another group's index says nothing");
    }

    #[test]
    fn a_backup_is_marked_also_where_the_clock_went_back() {
        let waits = Waiting {
            lost: [(20, 10)].into(),
            ..Waiting::default()
        };
        assert_eq!(
            [9, 10, 20, 21].map(|at| waits.marks(at)),
            [false, true, true, false]
        );
    }

    #[test]
    fn the_oldest_and_the_latest_backup_count_every_group_of_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let _old = add_backup(dir.path(), "app", 50, 2, 100);
        let _new = add_backup(dir.path(), "app", 9, 3, 500);
        let written = || {
            newest(
                dir.path(),
                &[7; 32],
                "app",
                |g, _| g == 3,
                &Seen::new(),
                true,
            )
            .1
        };
        assert_eq!(written(), Some((100, 500)));
        // The state of a full copy may list files too.
        let of = pack::History {
            app: "app".into(),
            group: 3,
            founding: "f0".into(),
        };
        let last = calimero_log::testing::entry(1, 700, None).log_id;
        let copied = copy::write_one(dir.path(), &[7; 32], of, last, (b"k", b"v"));
        assert_eq!(written(), None);
        for file in [
            manifest_path(&dir.path().join("app"), &copied),
            dir.path().join("app").join(&copied),
        ] {
            std::fs::remove_file(file).unwrap();
        }
        assert_eq!(written(), Some((100, 500)));
        std::fs::write(dir.path().join("app").join(file_name(1, 2, "1-1-a")), b"x").unwrap();
        assert_eq!(written(), None);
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

    #[test]
    fn only_a_plain_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join(KEYS).join("1.0.0");
        std::fs::create_dir(dir.path().join(KEYS)).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let link = dir.path().join("link");
        std::fs::write(dir.path().join("f"), b"1234").unwrap();
        std::os::unix::fs::symlink("f", &link).unwrap();
        assert_eq!(read_at_most(&link, 4).unwrap().unwrap(), b"1234");

        let refused = "it is not a plain file";
        let named = format!("{}: {refused}", pipe.display());
        type Reads = fn(&Path) -> Option<String>;
        let reads: [(&str, Reads, &str); 7] = [
            (
                "a small file",
                |at| read_at_most(at, 4).err().map(|e| e.to_string()),
                refused,
            ),
            (
                "a file's hash",
                |at| file_sha256(at).err().map(|e| e.to_string()),
                refused,
            ),
            (
                "a backup",
                |at| {
                    let read = listed_segments(&[7; 32], 1, "1-1-a", at, true);
                    read.err().map(|e| e.to_string())
                },
                refused,
            ),
            (
                "the kept key",
                |at| {
                    let dir = at.parent().unwrap().parent().unwrap();
                    let read = check_ours(dir, "1.0.0", &[1; 32], &[7; 32]);
                    read.err().map(|e| e.to_string())
                },
                &named,
            ),
            (
                "the key to keep",
                |at| {
                    let dir = at.parent().unwrap().parent().unwrap();
                    let kept = keep_cluster_key(dir, "1.0.0", &[1; 32], &[7; 32]);
                    kept.err().map(|e| e.to_string())
                },
                &named,
            ),
            (
                "any kept key",
                |at| {
                    let dir = at.parent().unwrap().parent().unwrap();
                    let key = cluster_key_from(dir, &[1; 32]);
                    key.err().map(|e| e.to_string())
                },
                &named,
            ),
            (
                "a note",
                |at| {
                    let name = at.file_name().unwrap().to_str().unwrap();
                    let note = read_note(at.parent().unwrap(), name);
                    note.err().map(|e| e.to_string())
                },
                &named,
            ),
        ];
        for (what, read, refused) in reads {
            let (tell, told) = std::sync::mpsc::channel();
            let at = pipe.clone();
            let _reader = std::thread::spawn(move || tell.send(read(&at)));
            let e = told.recv_timeout(Duration::from_secs(5));
            let e = e.unwrap_or_else(|_| panic!("{what}: still waits for the pipe"));
            assert_eq!(e.as_deref(), Some(refused), "{what}");
        }
        std::os::unix::fs::symlink(KEYS, dir.path().join(CODE)).unwrap();
        let e = code(dir.path(), &[7; 32]).unwrap_err().to_string();
        let kept = dir.path().join(CODE).join("1.0.0");
        assert_eq!(e, format!("{}: {refused}", kept.display()));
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
                app: true,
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
    fn a_backup_is_good_again_only_once_its_segments_are_known_not_to_wait() {
        let mut group = CheckedGroup {
            found: GroupBackup {
                written_at: Some(5),
                good: true,
                ..GroupBackup::default()
            },
            opened: Some(Opened {
                files: [None, None],
                segments: [hash_of("listed")].into(),
            }),
            ..CheckedGroup::default()
        };
        let waiting = Waiting {
            segments: [(hash_of("listed"), (5, 5))].into(),
            ..Waiting::default()
        };
        group.lacks_files(Some(&waiting));
        assert_eq!(group.found.reason.as_deref(), Some(reason::FILES));
        group.lacks_files(None);
        assert!(group.found.good && group.found.reason.is_none());

        group.lacks_files(Some(&waiting));
        group.read_again();
        group.lacks_files(Some(&waiting));
        assert_eq!(group.found.reason.as_deref(), Some(reason::FILES));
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
            app: true,
            index: Some(9),
            fault: None,
        };
        let check = |last: Option<&CheckedGroup>| check_newest(dir.path(), &key, &covered, last);
        let expect = |index: Option<u64>, reason: Option<&str>| GroupBackup {
            index,
            written_at: index.map(|_| 5),
            good: reason.is_none(),
            reason: reason.map(str::to_owned),
            pieces: None,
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

    /// Refused as it is: a kept key that is another cluster's or does not open, and, whichever
    /// release's keys are there, a newest system backup another key sealed.
    #[test]
    fn a_directory_of_another_cluster_is_refused_as_it_is() {
        let refused = |dir: &Path, says: &str| {
            let kept = |file: &str| std::fs::read(dir.join(KEYS).join(file)).ok();
            let before = (kept("1.0.0"), kept("1.1.0"));
            let e = check_ours(dir, "1.0.0", &[1; 32], &[7; 32]).unwrap_err();
            assert!(e.to_string().contains(says), "{e}");
            assert_eq!((kept("1.0.0"), kept("1.1.0")), before);
        };
        let dir = tempfile::tempdir().unwrap();
        assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &[8; 32]).unwrap());
        refused(dir.path(), "another cluster's backups");
        std::fs::write(dir.path().join(KEYS).join("1.0.0"), b"half").unwrap();
        refused(dir.path(), "does not open with this node's storage key");

        let name = file_name(9, 1, "1-1-abc");
        let dir = backed_up(&[8; 32], SYSTEM, &name);
        assert!(keep_cluster_key(dir.path(), "1.1.0", &[2; 32], &[8; 32]).unwrap());
        refused(dir.path(), "no system backup");
        // A newer snapshot whose manifest is not there yet says nothing.
        let newer = dir.path().join(SYSTEM).join(file_name(10, 1, "1-2-abc"));
        std::fs::write(newer, b"cut").unwrap();
        refused(dir.path(), "no system backup");
        assert!(check_ours(dir.path(), "1.0.0", &[1; 32], &[8; 32])
            .unwrap()
            .is_empty());

        // Damaged, but beside a backup this cluster's key opens: its own directory.
        std::fs::write(dir.path().join(KEYS).join("1.0.0"), b"half").unwrap();
        let newest = manifest_path(&dir.path().join(SYSTEM), &file_name(10, 1, "1-2-abc"));
        std::fs::write(newest, b"half").unwrap();
        assert!(check_ours(dir.path(), "1.0.0", &[1; 32], &[8; 32])
            .unwrap()
            .is_empty());
        refused(dir.path(), "no system backup");
    }

    /// A group is backed up only at or past the index of its newest backup there.
    #[test]
    fn a_group_is_backed_up_at_or_past_its_newest_backup() {
        let dir = tempfile::tempdir().unwrap();
        check_none_newer(dir.path(), "app", 3, 0).unwrap();
        std::fs::create_dir(dir.path().join("app")).unwrap();
        for (index, group) in [(8, 3), (9, 3), (20, 4)] {
            let name = file_name(index, group, "1-1-abc");
            let at = dir.path().join("app");
            std::fs::write(manifest_path(&at, &name), b"sealed").unwrap();
            std::fs::write(at.join(name), b"frames").unwrap();
        }
        let at = dir.path().join("app");
        std::fs::write(at.join(file_name(30, 3, "1-1-abc")), b"frames").unwrap();
        // One being written has its manifest first, and one that lost its file was there.
        std::fs::remove_file(at.join(file_name(9, 3, "1-1-abc"))).unwrap();
        let e = check_none_newer(dir.path(), "app", 3, 8).unwrap_err();
        assert!(e.to_string().contains("app backup at index 9"), "{e}");
        check_none_newer(dir.path(), "app", 3, 9).unwrap();
        check_none_newer(dir.path(), "app", 5, 1).unwrap();
    }

    /// The newest backup of every subject is the cluster's, and a directory that does not read is
    /// not taken for an empty one.
    #[test]
    fn a_directory_is_ours_only_with_every_subject_in_it() {
        let ours = [8; 32];
        for subject in ["0a1b2c", "tenant-org", "session-3"] {
            let dir = backed_up(&[9; 32], subject, &file_name(9, 7, "1-1-abc"));
            let e = check_ours(dir.path(), "1.0.0", &[1; 32], &ours).unwrap_err();
            assert!(e.to_string().contains(subject), "{e}");
        }
        // Damaged, in a directory whose kept key is this cluster's.
        let dir = backed_up(&[9; 32], "app", &file_name(9, 7, "1-1-abc"));
        assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &ours).unwrap());
        let unopened = check_ours(dir.path(), "1.0.0", &[1; 32], &ours).unwrap();
        assert_eq!(unopened, ["app"]);

        let dir = backed_up(&ours, "0a1b2c", &file_name(9, 7, "1-1-abc"));
        // The root of a disk has a directory of its own, and an operator may keep notes there.
        std::fs::create_dir(dir.path().join("lost+found")).unwrap();
        std::fs::write(dir.path().join("notes"), b"x").unwrap();
        assert!(check_ours(dir.path(), "1.0.0", &[1; 32], &ours)
            .unwrap()
            .is_empty());

        // Not a directory: it does not list, as one the node may not read.
        std::fs::write(dir.path().join(SYSTEM), b"x").unwrap();
        assert!(check_none_newer(dir.path(), SYSTEM, 1, 0).is_err());
        check_none_newer(dir.path(), "none", 1, 0).unwrap();
    }

    /// A new founding makes a new key: it is refused in the directory of the one before, on any
    /// release, also beside copies of that one's key for several releases.
    #[test]
    fn a_new_founding_is_refused_in_the_directory_of_the_one_before() {
        let (before, now) = ([8; 32], [7; 32]);
        let dir = backed_up(&before, SYSTEM, &file_name(9, 1, "1-1-abc"));
        let refused = |release: &str, storage_key: [u8; 32]| {
            check_ours(dir.path(), release, &storage_key, &now)
                .unwrap_err()
                .to_string()
        };
        assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &before).unwrap());
        assert!(refused("1.0.0", [1; 32]).contains("another cluster's backups"));
        assert!(refused("1.1.0", [2; 32]).contains("no system backup"));
        assert!(keep_cluster_key(dir.path(), "1.1.0", &[2; 32], &before).unwrap());
        for (release, storage_key) in [("1.0.0", [1; 32]), ("1.1.0", [2; 32])] {
            assert!(refused(release, storage_key).contains("another cluster's backups"));
        }
        assert!(refused("1.2.0", [3; 32]).contains("no system backup"));
    }

    /// Another cluster's backups in this cluster's directory: no restore takes one, none passes
    /// for the newest, and a pass leaves them and the bytes of files beside them as they are.
    #[test]
    fn a_foreign_backup_is_never_taken_changed_or_deleted() {
        let (ours, theirs) = ([7; 32], [9; 32]);
        let dir = tempfile::tempdir().unwrap();
        assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &ours).unwrap());
        let own = add_backup(dir.path(), "app", 5, 3, 100);
        let bring = |subject: &str, index: u64| {
            let name = file_name(index, 3, "1-1-abc");
            let from = backed_up(&theirs, subject, &name);
            let to = dir.path().join(subject);
            std::fs::create_dir_all(&to).unwrap();
            let name = stored_name(subject, &name);
            move_backup(&from.path().join(subject), &to, &name).unwrap();
            name
        };
        let foreign = bring("elsewhere", 9);
        let lower = bring("app", 2);
        for subject in ["app", "elsewhere"] {
            let key = file_key(&theirs, subject);
            keep_segment(dir.path(), subject, &key, &"a".repeat(64), b"x", None).unwrap();
        }
        // Noted long ago: it goes as soon as it is known that no backup lists it.
        let noted = [(segment_name(&file_key(&theirs, "app"), &"a".repeat(64)), 1)];
        let noted = serde_json::to_vec(&BTreeMap::from(noted)).unwrap();
        put_file(&dir.path().join("app").join(SEGMENTS), UNLISTED, &noted).unwrap();
        let files = || {
            let mut all = BTreeMap::new();
            for at in ["app", "elsewhere"].map(|s| dir.path().join(s)) {
                for at in [at.clone(), at.join(SEGMENTS)] {
                    for name in names(&at).unwrap() {
                        if let Ok(bytes) = std::fs::read(at.join(&name)) {
                            let _none = all.insert(at.join(name), bytes);
                        }
                    }
                }
            }
            all
        };
        let before = files();
        assert_eq!(before.len(), 9);

        let unopened = check_ours(dir.path(), "1.0.0", &[1; 32], &ours).unwrap();
        assert_eq!(unopened, ["elsewhere"]);
        for (subject, name) in [("elsewhere", &foreign), ("app", &lower)] {
            let e = find(dir.path(), &ours, subject, name).unwrap_err();
            assert_eq!(e.code(), "BAD_BACKUP", "{e}");
            assert!(!drop_orphans(dir.path(), subject, Duration::ZERO, None).unwrap());
        }
        let newest = |subject: &str| find_newest(dir.path(), &ours, subject, |_, _| true);
        assert!(newest("elsewhere")
            .unwrap_err()
            .to_string()
            .contains(&foreign));
        assert_eq!(newest("app").unwrap().name, own);
        let covered = Covered {
            app: true,
            subject: "app".to_owned(),
            group: 3,
            index: Some(5),
            fault: None,
        };
        let mut checked = check_newest(dir.path(), &ours, &covered, None);
        assert!(checked.found.good);
        let key = file_key(&ours, "app");
        checked.may_prune = true;
        checked
            .prune_segments(dir.path(), "app", &key, None)
            .unwrap();
        assert_eq!(files(), before);

        let higher = bring("app", 8);
        assert!(newest("app").unwrap_err().to_string().contains(&higher));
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
