//! What a backup pass did and found: its report, and each group's newest backup as it was last
//! judged ([`check_newest`]).
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/operator/#backups)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::found::newest;
use super::manifest::{manifest_path, parse_name, BackupError};
use super::names;
use super::segments::{
    opens_whole, prune_segments, segment_tag, SegmentHash, Span, Waiting, SEGMENTS,
};
use super::uploads::Uploads;
use crate::component::parse_hex32;

/// What a backup did with each group it listed (`Node::backup`, `POST /ops/backup`'s
/// answer): nothing a backup leaves out is silent
/// ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupReport {
    /// How many snapshots it wrote (a snapshot the directory holds already is not written again).
    pub written: usize,
    /// The subjects (an app id, [`SYSTEM`](super::SYSTEM), a tenant subject) whose backup the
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
    /// What the node has applied of it.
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
    pub(crate) const GAP: &str = "gap"; // entries are in no pack of this node, and no full copy is after them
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
    pub(super) group: u64,
    /// Whether it is an app's group, whose complete backup holds an app's state.
    pub(super) app: bool,
    pub(crate) found: GroupBackup,
    /// The newest backup as it last opened: while its files are unchanged they are not read again.
    pub(super) opened: Option<Opened>,
    /// The newest backup's file, when it does not open.
    pub(crate) damaged: Option<String>,
    /// Its directory when it was last listed, and when that was.
    pub(super) listed: Option<(Directory, Instant)>,
    pub(super) seen: Seen,
    /// When the oldest and the latest backup of the subject were written; `None`: one of them does
    /// not say.
    pub(super) written: Option<Span>,
    /// Whether this pass looked at the directory again ([`Self::stands`]).
    pub(crate) relisted: bool,
    /// Whether [`Self::prune_segments`] may delete in this pass: every note of what waits read.
    pub(crate) may_prune: bool,
    /// Whether it did its work since the directory changed: no segment the newest backup lists is
    /// noted as unlisted then.
    pub(super) pruned: bool,
    /// The segments the full copy its pieces go on from lists: they stay with it.
    pub(super) base: Arc<[SegmentHash]>,
    /// Older backups [`Self::drop_uploaded`] read last, so that it reads none again unchanged.
    pub(super) read_before: Vec<Opened>,
}

/// What a clean-up left of an app's backup in pieces.
#[derive(Clone, Debug)]
pub(crate) struct SegmentsKept {
    /// A time before the oldest full copy left was taken, Unix seconds: nothing left lists a segment
    /// that no state has listed since before.
    pub(crate) oldest: u64,
    /// The segments of the copy its pieces go on from.
    pub(crate) segments: Arc<[SegmentHash]>,
}

/// What reading a backup whole found.
#[derive(Clone, Debug)]
pub(super) struct Opened {
    /// The file and its manifest.
    pub(super) files: [Option<FileStamp>; 2],
    /// The segments of the files its state lists.
    pub(super) segments: Arc<[SegmentHash]>,
}

impl CheckedGroup {
    /// The backup at `now` of an app whose entries are in packs, whose state lists `segments`. Without
    /// `kept` one that a pack or a copy may list stays, though the state does not list it.
    pub(crate) fn of_pieces(
        group: u64,
        found: GroupBackup,
        segments: Arc<[SegmentHash]>,
        kept: Option<SegmentsKept>,
        now: u64,
        last: Option<&Self>,
    ) -> Self {
        let same =
            |l: &Self| l.opened.is_some() && l.group == group && l.found.index == found.index;
        Self {
            group,
            app: true,
            relisted: kept.is_some() || !last.is_some_and(same),
            written: Some((kept.as_ref().map_or(0, |k| k.oldest), now)),
            base: kept.map_or_else(Arc::default, |k| k.segments),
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
        let listed: HashSet<_> = (segments.iter().chain(&*self.base))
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
    pub(super) fn stands(&self, group: u64, listed: Option<&(Directory, Instant)>) -> bool {
        let same = self.listed.as_ref().zip(listed);
        self.group == group
            && same.is_some_and(|(then, now)| then.0 == now.0 && now.1 - then.1 < RELIST_AFTER)
            && self.still_opens()
    }

    /// Whether the newest file and its manifest opened, and are still as they were then.
    pub(super) fn still_opens(&self) -> bool {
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
pub(super) type Seen = HashMap<u64, u64>;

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

pub(super) const SETTLED: Duration = Duration::from_secs(3); // longer than any file system's clock ticks
pub(crate) const RELIST_AFTER: Duration = Duration::from_secs(10 * 60); // operator.mdx names it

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
        base: Arc::default(),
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
pub(super) struct Directory {
    pub(super) inode: (u64, u64),
    changed: (i64, i64),
}

impl Directory {
    /// The one at `at`, unless it changed in the last [`SETTLED`] or, by this clock, later than
    /// `now`: another change could then show the same time.
    pub(super) fn settled(at: &Path, now: SystemTime) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;

        let m = std::fs::metadata(at).ok()?;
        let changed = UNIX_EPOCH + Duration::from_secs(m.ctime().try_into().ok()?);
        (now.duration_since(changed).ok()? > SETTLED).then(|| Self {
            inode: (m.dev(), m.ino()),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }
}

pub(crate) fn stamp(path: PathBuf) -> Option<FileStamp> {
    let m = std::fs::metadata(&path).ok()?;
    Some((path, m.len(), m.modified().ok()?))
}
