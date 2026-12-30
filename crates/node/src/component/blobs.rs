//! A component app's files: the host's record of each file the app holds, kept by
//! references in state (host-tracked retention).
//!
//! The bytes live in the cluster's blob store as segments, spread to a majority and fetched
//! from a peer when missing. An app holds a file while a stored value refers to it
//! (a `BlobRef`, CBOR tag `calimero_app_host::BLOB_REF_TAG`), plus [`BLOB_IDLE_MS`] after
//! it was made or after its last reference went, so a call can make it and then attach.
//! Every replica counts the references from the diffs it applies and the values they
//! replace, and forgets an idle blob against entry timestamps (never a node's clock), so
//! all replicas agree. The leader then collects the bytes (`Node::collect_blob`, unless
//! another app holds the same content) and logs that it did
//! (`ComponentCmd::BlobsCollected`).
//!
//! The records are host-owned: hidden rows of the group (`rows::CBLOB`) and, in
//! memory, an ordered map shared with runs as their view of the app's files.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use calimero_log::{Bytes, GroupState, StateTx};
use serde::{Deserialize, Serialize};

use crate::app::rows;
use crate::component::{parse_hex32, FileMark, RunInputRef};
use crate::files::SEGMENT_BYTES;

/// How long a blob nothing refers to is held: after its upload, or after the last value
/// referring to it was overwritten or deleted.
pub const BLOB_IDLE_MS: u64 = 60 * 60 * 1_000;
/// Idle blobs one entry forgets at most; the rest go with later entries.
pub const BLOB_EXPIRY_STEP: usize = 256;
/// Files one component app holds at most; a body or an upload past it is refused.
pub const MAX_COMPONENT_BLOBS: usize = 100_000;
/// Refs one app may leave unreferenced in another before its next delivery is refused.
pub const MAX_UNREFERENCED_PER_SOURCE: usize = 256;
/// Apps one record may name as the origin of its bytes.
pub const MAX_REF_SOURCES: usize = 64;
/// Forgotten blobs whose bytes wait for the leader to collect them; past it the oldest are
/// dropped from the queue (their bytes stay in the store until the owner's delete).
pub const MAX_COLLECT_QUEUE: usize = 4_096;
/// Blobs one `BlobsCollected` entry names at most.
pub const COLLECT_BATCH: usize = 64;
/// Key of the owner's switch of the app's bytes egress in `rows::CBLOB` ([`EgressSwitch`]).
pub(crate) const EGRESS_KEY: &[u8] = b"egress";
/// Key of the egress log's running totals in `rows::CBLOB` ([`EgressTotals`]).
pub(crate) const EGRESS_TOTALS_KEY: &[u8] = b"egrsum";
/// Prefix of an egress log row's key in `rows::CBLOB`, before its sequence number (8 bytes,
/// big-endian): 14 bytes, never a blob id.
pub(crate) const EGRESS_LOG_KEY: &[u8] = b"egrlog";
/// Key of the export log's running totals in `rows::CBLOB` ([`EgressTotals`]).
pub(crate) const EXPORT_TOTALS_KEY: &[u8] = b"expsum";
/// Prefix of an export log row's key in `rows::CBLOB`, laid out as [`EGRESS_LOG_KEY`].
pub(crate) const EXPORT_LOG_KEY: &[u8] = b"explog";
/// How long a stream of the same caller and files folds into the newest row of the egress log.
pub const EGRESS_FOLD_MS: u64 = 60_000;
/// Rows of an app's egress log and of its export log; a row past it drops the oldest.
pub const MAX_EGRESS_LOG: usize = 1_000;
/// Bytes of who took the bytes out, as a row names it (`account:<id>`, `key:<id>`, `public`).
pub const MAX_EGRESS_BY_BYTES: usize = 160;
/// Distinct refs a log row names; a stream of more still counts them all in `ref_count`.
pub const MAX_EGRESS_ROW_REFS: usize = 16;

/// The owner's switch of the app's bytes egress: while it is not `on`, a stream to a caller
/// outside the owner and the organization's members answers `404`. Never set means off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressSwitch {
    pub on: bool,
    /// `account:<id>` of the person who set it, with a passkey.
    pub by: String,
    /// When they set it (the entry's time).
    pub at_ms: u64,
    /// The app's `egress_epoch` then: a switch set under another one is off.
    #[serde(default)]
    pub epoch: u64,
}

/// The app's bytes egress as its leader holds it: the switch, and the log when asked for.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EgressState {
    pub switch: Option<EgressSwitch>,
    pub rows: Vec<EgressRow>,
    pub totals: EgressTotals,
    /// The export log: exports by the owner and the organization's members.
    #[serde(default)]
    pub export_rows: Vec<EgressRow>,
    #[serde(default)]
    pub export_totals: EgressTotals,
}

impl EgressState {
    /// The `egress_epoch` the switch is on under, while it is on.
    #[must_use]
    pub fn on_under(&self) -> Option<u64> {
        self.switch.as_ref().filter(|s| s.on).map(|s| s.epoch)
    }
}

/// What every stream of the app took out since its first, which the log's trimming keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressTotals {
    /// Streams logged, ever.
    pub rows: u64,
    /// Bytes those streams send, ever.
    pub bytes: u64,
}

/// One row of an app's egress log: a stream that started to a caller outside the owner and the
/// organization's members.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressRow {
    /// Its place in the app's log, from 1.
    pub seq: u64,
    /// The files the stream names (hex), the first [`MAX_EGRESS_ROW_REFS`] distinct ones.
    pub refs: Vec<String>,
    /// How many distinct files the stream names.
    pub ref_count: u64,
    /// Set for an export of the whole app (its state and files), which trimming keeps over a
    /// single file's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
    /// The caller as the node authenticated it: `account:<id>` or `key:<id>`.
    pub by: String,
    /// The bytes the stream sends; the sum of the streams a row folds.
    pub bytes: u64,
    /// When the stream started (the entry's time); the first of the streams a row folds.
    pub at_ms: u64,
    /// How many streams of the same caller and files the row holds: one starting within
    /// [`EGRESS_FOLD_MS`] of the row's first folds into it.
    #[serde(default = "one")]
    pub count: u64,
}

fn one() -> u64 {
    1
}

impl EgressRow {
    /// Whether `next` is one more stream of this row's caller and files, started in its window.
    fn folds(&self, next: &Self) -> bool {
        self.by == next.by
            && self.refs == next.refs
            && self.ref_count == next.ref_count
            && next.at_ms.saturating_sub(self.at_ms) < EGRESS_FOLD_MS
    }
}

/// What the host records of one of a component app's blobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobRecord {
    pub size: u64,
    pub mime: String,
    /// Stored values referring to it.
    pub refs: u64,
    /// When it became unreferenced (its upload, or its last reference going); meaningless
    /// while `refs > 0`.
    pub idle_since_ms: u64,
    /// What opening the file needs beyond the ciphertext.
    pub file: FileSeal,
    /// A job's copy its submit's entry did not pay for: forgetting it gives back nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncharged: bool,
}

impl BlobRecord {
    /// Whether this file may be a part of a join: segments are listed as they are, so all but
    /// the joined file's `last` must be whole.
    #[must_use]
    pub fn whole_part(&self, last: bool) -> bool {
        self.size > 0 && (last || self.size.is_multiple_of(SEGMENT_BYTES as u64))
    }

    /// Whether a run, a job or a log holds this file beyond its references: a join never
    /// consumes it.
    #[must_use]
    pub fn pinned(&self) -> bool {
        let seal = &self.file;
        seal.held || seal.log || seal.final_refs != 0 || self.uncharged
    }
}

/// Whether recording a ref that names `sources` would give the file in `records` more origins
/// than [`MAX_REF_SOURCES`].
#[must_use]
pub fn sources_overflow(records: &Blobs, id: &[u8; 32], sources: &[String]) -> bool {
    let held = records.get(id).map_or(&[][..], |r| &r.file.sources[..]);
    held.iter().chain(sources).collect::<BTreeSet<_>>().len() > MAX_REF_SOURCES
}

/// Whether recording `files` with `sources` would give one of them more origins than
/// [`MAX_REF_SOURCES`].
#[must_use]
pub fn files_overflow(records: &Blobs, files: &[FileMark], sources: &[String]) -> bool {
    (files.iter().filter_map(|f| parse_hex32(&f.id)))
        .any(|id| sources_overflow(records, &id, sources))
}

/// The apps the files `inputs` name were received from, sorted once each; none when one is no
/// file the app holds, or a file `outputs` name would then have more origins than
/// [`MAX_REF_SOURCES`].
#[must_use]
pub fn taint_of(
    records: &Blobs,
    inputs: &[RunInputRef],
    outputs: &[FileMark],
) -> Option<Vec<String>> {
    let mut taint = BTreeSet::new();
    for input in inputs {
        let seal = parse_hex32(&input.id)
            .and_then(|id| records.get(&id))
            .map(|r| &r.file)?;
        taint.extend(seal.sources.iter().cloned());
    }
    let taint: Vec<String> = taint.into_iter().collect();
    let over = taint.len() > MAX_REF_SOURCES || files_overflow(records, outputs, &taint);
    (!over).then_some(taint)
}

/// `sources` added to the origins of the received bytes `seal` records; bytes that are the
/// app's own stay so.
pub(crate) fn add_sources(seal: &mut FileSeal, sources: &[String]) {
    if !seal.sources.is_empty() {
        seal.sources.extend_from_slice(sources);
        seal.sources.sort();
        seal.sources.dedup();
    }
}

impl BlobRecord {
    /// The mark of the sealed file this record names as `id`, as an xcall carries it.
    #[must_use]
    pub fn mark(&self, id: &[u8; 32]) -> Option<FileMark> {
        let seal = &self.file;
        Some(FileMark {
            id: hex::encode(id),
            size: self.size,
            sha256: seal.sha256.clone(),
            segments: seal.segments.clone(),
            content_type: seal.content_type.clone(),
        })
    }

    /// The record of the sealed file `mark` names, unreferenced and idle from `ts_ms`, and its
    /// id; none when the mark's id is not the hash of its segment list.
    #[must_use]
    pub fn sealed(mark: &FileMark, ts_ms: u64) -> Option<([u8; 32], Self)> {
        let id = <[u8; 32]>::try_from(hex::decode(&mark.id).ok()?).ok()?;
        mark.segment_hashes()?;
        let record = Self {
            size: mark.size,
            mime: mark.content_type.clone().unwrap_or_default(),
            refs: 0,
            idle_since_ms: ts_ms,
            file: FileSeal {
                sha256: mark.sha256.clone(),
                segments: mark.segments.clone(),
                output: false,
                log: false,
                held: false,
                final_refs: 0,
                uploader: None,
                content_type: mark.content_type.clone(),
                sources: Vec::new(),
            },
            uncharged: false,
        };
        Some((id, record))
    }
}

/// What the record of a sealed file adds to a blob's: its content's hash and its segments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSeal {
    /// SHA-256 of the content.
    pub sha256: Bytes,
    /// Hex SHA-256 of each segment, in order.
    pub segments: Vec<String>,
    /// Set when the file is an output of a done compute run: the only kind of file that
    /// can be published.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output: bool,
    /// Set when the file is the module log of a run attempt: read only through the app's file
    /// gate, never published, never an input of a run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub log: bool,
    /// Set once the file is an input or a non-final output of a run that names its
    /// final steps. It stays set; [`Self::leaves`] says whether the file may
    /// still leave the app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// How many run records name the file as a final output. While one does, a held
    /// file may still leave: a run's final output is not hidden by another run's use of it.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub final_refs: u32,
    /// The account whose call body the file is, as the call's route authenticated it; none for
    /// a file a run made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    /// The content type the file was first made or uploaded with (also the record's `mime`);
    /// none for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// The apps the bytes were received from with an xcall, each sorted once, forwarders included:
    /// they leave this app to a non-member, or are read as content, only while egress is open for
    /// every one of them. Empty for bytes this app made or uploaded itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

impl FileSeal {
    /// Whether a caller whose uploads are recorded under any of `uploaders` may name the file as
    /// an input of a new run: any file that may leave, or a held upload of its own. Another run's
    /// held output, and another caller's held upload, are never an input, so no run passes
    /// them on as a final output.
    ///
    /// `own_outputs`: a file is named by its bytes, so a run's output can be a file the caller
    /// uploaded (a step that writes its input back out); with it set, that upload stays the
    /// caller's to name, as it has the bytes already. Without it any run output is refused.
    #[must_use]
    pub fn named_by(&self, uploaders: &[&str], own_outputs: bool) -> bool {
        self.leaves()
            || ((own_outputs || !self.output)
                && self
                    .uploader
                    .as_deref()
                    .is_some_and(|u| uploaders.contains(&u)))
    }

    /// Whether the file may be listed, exported or published: no run holds it, or some
    /// run's record names it a final output.
    #[must_use]
    pub fn leaves(&self) -> bool {
        !self.held || self.final_refs > 0
    }

    /// The file's id by its content: the hash of its segment list, whatever key its record has.
    #[must_use]
    pub fn content_id(&self) -> Option<String> {
        let segments: Vec<[u8; 32]> = (self.segments.iter())
            .map(|s| super::parse_hex32(s))
            .collect::<Option<_>>()?;
        Some(hex::encode(calimero_sealed::file::file_id(&segments)))
    }
}

/// A blob forgotten by retention: its id, the quota it held, and the segments of a sealed file.
pub type Expired = ([u8; 32], Option<u64>);

/// A component app's blobs, by SHA-256.
pub type Blobs = Arc<BTreeMap<[u8; 32], BlobRecord>>;

/// The app's blobs on a replica: the records, and the unreferenced ones by the time they
/// became so (rebuilt from the records on load).
#[derive(Clone, Debug, Default)]
pub struct BlobTable {
    pub records: Blobs,
    idle: BTreeSet<(u64, [u8; 32])>,
    /// The unreferenced records by the account that sent them: rebuilt from the records on load.
    unreferenced: HashMap<String, usize>,
    /// The segments the files list, by hash, to how many times they are listed (a file is named
    /// by its content, so files may share a segment): rebuilt from the records on load.
    segments: HashMap<String, usize>,
    /// The segments the entry being applied lists and no file did before it.
    pub newly_listed: Vec<String>,
    /// Counts the changes a view can see through `files.info` (a file made or forgotten, or
    /// its size, type or hash changed; not its reference count): live views that read a
    /// file's metadata run again when it moves.
    pub visible_changes: u64,
    /// The owner's switch of the app's bytes egress; none until first set (off).
    pub egress: Option<EgressSwitch>,
    /// The app's egress log: streams to callers outside the organization.
    pub egress_log: StreamLog,
    /// The app's export log: exports by the owner and the organization's members.
    pub export_log: StreamLog,
}

impl BlobTable {
    /// The hashes of the segments the files list.
    pub fn listed_segments(&self) -> impl Iterator<Item = &String> {
        self.segments.keys()
    }

    /// How many of the app's records are unreferenced and were sent by `uploader`.
    #[must_use]
    pub fn unreferenced_from(&self, uploader: &str) -> usize {
        self.unreferenced.get(uploader).copied().unwrap_or(0)
    }

    /// The `egress_epoch` the owner turned the app's bytes egress on under, while it is on.
    #[must_use]
    pub fn egress_epoch(&self) -> Option<u64> {
        self.egress.as_ref().filter(|e| e.on).map(|e| e.epoch)
    }

    /// A person set the app's bytes egress on or off.
    pub fn set_egress(&mut self, tx: &mut StateTx<'_>, switch: EgressSwitch) {
        match crate::stored::row(&switch) {
            Ok(v) => tx.put_hidden(rows::CBLOB, EGRESS_KEY, &v),
            Err(e) => tx.fail(e),
        }
        self.egress = Some(switch);
    }

    /// Append a row to the egress log (its `seq` is set here).
    pub fn log_egress(&mut self, tx: &mut StateTx<'_>, row: EgressRow) {
        self.egress_log.push(tx, &EGRESS_KEYS, row);
    }

    /// Append a row to the export log (its `seq` is set here).
    pub fn log_export(&mut self, tx: &mut StateTx<'_>, row: EgressRow) {
        self.export_log.push(tx, &EXPORT_KEYS, row);
    }

    /// Whether a sealed file of the app lists segment `hash`.
    #[must_use]
    pub fn holds_segment(&self, hash: &str) -> bool {
        self.segments.contains_key(hash)
    }

    /// Whether a blob has been idle for [`BLOB_IDLE_MS`] at `now_ms`.
    #[must_use]
    pub fn idle_due(&self, now_ms: u64) -> bool {
        self.idle
            .first()
            .is_some_and(|(since, _)| since.saturating_add(BLOB_IDLE_MS) <= now_ms)
    }

    fn index_segments(&mut self, record: &BlobRecord) {
        for hash in &record.file.segments {
            let listed = self.segments.entry(hash.clone()).or_default();
            *listed += 1;
            if *listed == 1 {
                self.newly_listed.push(hash.clone());
            }
        }
    }

    fn unindex_segments(&mut self, id: &[u8; 32]) {
        let Some(record) = self.records.get(id) else {
            return;
        };
        for hash in &record.file.segments {
            if let Some(n) = self.segments.get_mut(hash) {
                *n -= 1;
                if *n == 0 {
                    let _gone = self.segments.remove(hash);
                }
            }
        }
    }

    /// Read the records from the group's rows (a restart, a snapshot install).
    pub fn load(&mut self, state: &GroupState) -> eyre::Result<()> {
        let mut records = BTreeMap::new();
        let mut egress = None;
        let (mut egress_log, mut export_log) = (StreamLog::default(), StreamLog::default());
        state.scan_hidden(rows::CBLOB, |k, v| {
            if k == EGRESS_KEY {
                egress = Some(
                    crate::stored::read(v)
                        .map_err(|e| eyre::eyre!("the bytes egress switch is unreadable: {e}"))?,
                );
            }
            egress_log.read(&EGRESS_KEYS, k, v)?;
            export_log.read(&EXPORT_KEYS, k, v)?;
            if let Ok(id) = <[u8; 32]>::try_from(k) {
                let r = crate::stored::read::<BlobRecord>(v)
                    .map_err(|e| eyre::eyre!("a blob record is unreadable: {e}"))?;
                let _prev = records.insert(id, r);
            }
            Ok(true)
        })?;
        self.idle = records
            .iter()
            .filter(|(_, r)| r.refs == 0)
            .map(|(id, r)| (r.idle_since_ms, *id))
            .collect();
        self.unreferenced = HashMap::new();
        for record in records.values() {
            track(&mut self.unreferenced, None, Some(record));
        }
        self.segments = HashMap::new();
        for hash in records.values().flat_map(|r| &r.file.segments) {
            *self.segments.entry(hash.clone()).or_default() += 1;
        }
        self.records = Arc::new(records);
        self.egress = egress;
        self.egress_log = egress_log.settled();
        self.export_log = export_log.settled();
        Ok(())
    }

    /// Record a file an entry finished, unreferenced: held [`BLOB_IDLE_MS`] from `ts_ms` unless
    /// a value stored by the same entry or a later one refers to it. Not bounded by
    /// [`MAX_COMPONENT_BLOBS`]: the guest was already told it exists.
    pub fn add_file(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        sources: &[String],
    ) {
        let _new = self.add_sealed(tx, mark, ts_ms, sources, |_| {});
    }

    /// [`Self::add_file`] for a file `uploader` uploaded.
    pub fn add_uploaded(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        uploader: Option<String>,
    ) {
        let _new = self.add_sealed(tx, mark, ts_ms, &[], |seal| {
            seal.uploader = uploader;
            seal.sources.clear();
        });
    }

    /// [`Self::add_file`] for a file an xcall delivered from `sources`, sent by `uploader`.
    pub fn add_received(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        uploader: String,
        sources: &[String],
    ) {
        let _new = self.add_sealed(tx, mark, ts_ms, sources, |seal| {
            seal.uploader = Some(uploader);
        });
    }

    /// [`Self::add_file`] for an output of a done compute run: the file may be published. Whether
    /// the app had no file of its bytes.
    pub fn add_output(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        sources: &[String],
    ) -> bool {
        self.add_sealed(tx, mark, ts_ms, sources, |seal| seal.output = true)
    }

    /// Records `record`'s bytes as the job file `key`, a record only its job uses and never an
    /// app file's, held from the start; one the job has already is kept as it is. Whether it is new.
    pub fn add_job_file(
        &mut self,
        tx: &mut StateTx<'_>,
        key: [u8; 32],
        mut record: BlobRecord,
        ts_ms: u64,
    ) -> bool {
        if self.records.contains_key(&key) {
            return false;
        }
        (record.refs, record.idle_since_ms) = (0, ts_ms);
        let seal = &mut record.file;
        (seal.held, seal.final_refs, seal.uploader) = (true, 0, None);
        let _new = self.idle.insert((ts_ms, key));
        self.put(tx, key, record);
        true
    }

    /// Marks file `id` as one forgetting gives nothing back for: its charge moved to another.
    pub fn waive_charge(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32]) {
        if let Some(mut r) = self.records.get(id).cloned().filter(|r| !r.uncharged) {
            r.uncharged = true;
            self.put(tx, *id, r);
        }
    }

    /// Holds the unreferenced file `id` from `ts_ms` on, as a new mark of it would: an xcall
    /// queued with it keeps it at least as long as the message may be delivered.
    pub fn retain_idle(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32], ts_ms: u64) {
        let Some(mut r) = self.records.get(id).cloned() else {
            return;
        };
        if r.refs == 0 && r.idle_since_ms < ts_ms {
            let _was = self.idle.remove(&(r.idle_since_ms, *id));
            r.idle_since_ms = ts_ms;
            let _new = self.idle.insert((ts_ms, *id));
            self.put(tx, *id, r);
        }
    }

    /// Holds the sealed file `id` inside the run that reads or made it, for good.
    pub fn hold(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32]) {
        let Some(mut record) = self.records.get(id).cloned() else {
            return;
        };
        if record.file.held {
            return;
        }
        record.file.held = true;
        self.put(tx, *id, record);
    }

    /// Adds `delta` to the count of run records that name the sealed file `id` a final output;
    /// whether the app holds the file.
    pub fn count_final(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32], delta: i64) -> bool {
        let Some(mut record) = self.records.get(id).cloned() else {
            return false;
        };
        let seal = &mut record.file;
        let was = seal.final_refs;
        let next = i64::from(was)
            .saturating_add(delta)
            .clamp(0, i64::from(u32::MAX));
        seal.final_refs = u32::try_from(next).unwrap_or(u32::MAX);
        if seal.final_refs != was {
            self.put(tx, *id, record);
        }
        true
    }

    /// [`Self::add_file`] for the module log of a run attempt.
    pub fn add_log(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        sources: &[String],
    ) {
        let _new = self.add_sealed(tx, mark, ts_ms, sources, |seal| seal.log = true);
    }

    fn add_sealed(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        sources: &[String],
        tag: impl FnOnce(&mut FileSeal),
    ) -> bool {
        let Some((id, mut record)) = BlobRecord::sealed(mark, ts_ms) else {
            return false;
        };
        let sources: Vec<String> = sources
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if let Some(prev) = self.records.get(&id) {
            // A file is named by its content: a file the app holds is this one. Its references
            // and its first uploader stay; an output or log mark adds to it, and an unreferenced
            // file is held again from this mark, so whoever made it has the idle time to keep it.
            let mut kept = prev.clone();
            let seal = &mut kept.file;
            let first = seal.uploader.take();
            tag(seal);
            seal.uploader = first.or(seal.uploader.take());
            add_sources(seal, &sources);
            if kept.refs == 0 && kept.idle_since_ms < ts_ms {
                let _was = self.idle.remove(&(kept.idle_since_ms, id));
                kept.idle_since_ms = ts_ms;
                let _new = self.idle.insert((ts_ms, id));
            }
            let prev = &self.records[&id];
            if kept != *prev {
                self.put(tx, id, kept);
            }
            return false;
        }
        tag(&mut record.file);
        record.file.sources = sources;
        let _new = self.idle.insert((ts_ms, id));
        self.put(tx, id, record);
        true
    }

    /// Forget a blob; whether the app held it.
    pub fn forget(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32]) -> bool {
        self.unindex_segments(id);
        let Some(prev) = Arc::make_mut(&mut self.records).remove(id) else {
            return false;
        };
        let _was = self.idle.remove(&(prev.idle_since_ms, *id));
        track(&mut self.unreferenced, Some(&prev), None);
        self.visible_changes = self.visible_changes.wrapping_add(1);
        tx.delete_hidden(rows::CBLOB, id);
        true
    }

    /// The apps the bytes of the files `parts` were received from, with `taint`, each once.
    #[must_use]
    pub fn join_sources(&self, parts: &[String], taint: &[String]) -> Vec<String> {
        let held = (parts.iter())
            .filter_map(|p| self.records.get(&parse_hex32(p)?))
            .flat_map(|r| r.file.sources.iter());
        let all: BTreeSet<&String> = held.chain(taint).collect();
        all.into_iter().cloned().collect()
    }

    /// Why a join of `parts` into `mark` is refused, if it is: a part the app does not hold,
    /// one a run or job holds, or one a value still refers to once the entry's `deltas` apply,
    /// or a mark that is not the parts in order.
    #[must_use]
    pub fn join_refusal(
        &self,
        mark: &FileMark,
        parts: &[String],
        deltas: &BTreeMap<[u8; 32], i64>,
    ) -> Option<&'static str> {
        let (mut segments, mut size) = (Vec::new(), 0u64);
        let mut seen = BTreeSet::new();
        let last = parts.len().saturating_sub(1);
        if parts.is_empty() {
            return Some("conflict: a join without parts");
        }
        for (at, part) in parts.iter().enumerate() {
            let raw = parse_hex32(part);
            let record = raw.and_then(|raw| self.records.get(&raw));
            let record = record.filter(|_| seen.insert(part));
            let (Some(raw), Some(record)) = (raw, record) else {
                return Some("conflict: a join part is missing or repeated");
            };
            let refs = i64::try_from(record.refs)
                .unwrap_or(i64::MAX)
                .saturating_add(deltas.get(&raw).copied().unwrap_or(0));
            if *part != mark.id && (record.pinned() || refs > 0) {
                return Some("conflict: a join part is in use");
            }
            if !record.whole_part(at == last) {
                return Some("conflict: a join part is not whole segments");
            }
            segments.extend(record.file.segments.iter());
            size = size.saturating_add(record.size);
        }
        let listed = mark.segments.iter().eq(segments);
        (!listed || size != mark.size).then_some("conflict: the join is not its parts")
    }

    /// Forgets the `parts` a join of file `id` consumed, with each one's charge; a part that is
    /// `id` itself stays, and so does one a value still refers to. The segments stay, listed by
    /// the joined file.
    pub fn consume_parts(
        &mut self,
        tx: &mut StateTx<'_>,
        id: &str,
        parts: &[String],
    ) -> Vec<Expired> {
        let mut gone = Vec::new();
        for part in parts.iter().filter(|p| *p != id) {
            let Some(raw) = parse_hex32(part) else {
                continue;
            };
            let Some(record) = self.records.get(&raw).filter(|r| r.refs == 0) else {
                continue;
            };
            let size = (!record.uncharged).then_some(record.size);
            if self.forget(tx, &raw) {
                gone.push((raw, size));
            }
        }
        gone
    }

    /// Change the reference counts by `deltas` (from one applied diff). References to a blob
    /// the app does not hold change nothing; a count reaching zero starts the idle time.
    pub fn count(&mut self, tx: &mut StateTx<'_>, deltas: &BTreeMap<[u8; 32], i64>, ts_ms: u64) {
        for (id, delta) in deltas {
            let Some(mut r) = self.records.get(id).cloned() else {
                continue;
            };
            let before = r.refs;
            r.refs = if *delta >= 0 {
                before.saturating_add(delta.unsigned_abs())
            } else {
                before.saturating_sub(delta.unsigned_abs())
            };
            if r.refs == before {
                continue;
            }
            if before == 0 {
                let _was = self.idle.remove(&(r.idle_since_ms, *id));
            }
            if r.refs == 0 {
                r.idle_since_ms = ts_ms;
                let _new = self.idle.insert((ts_ms, *id));
            }
            self.put(tx, *id, r);
        }
    }

    /// Forget the blobs idle for [`BLOB_IDLE_MS`] at `now_ms`, at most [`BLOB_EXPIRY_STEP`];
    /// returns them, with the size of each, which was charged to the quota.
    pub fn expire(&mut self, tx: &mut StateTx<'_>, now_ms: u64) -> Vec<Expired> {
        let due: Vec<(u64, [u8; 32])> = self
            .idle
            .iter()
            .take_while(|(since, _)| since.saturating_add(BLOB_IDLE_MS) <= now_ms)
            .take(BLOB_EXPIRY_STEP)
            .copied()
            .collect();
        due.into_iter()
            .filter_map(|(_, id)| {
                let size = (self.records.get(&id))
                    .filter(|r| !r.uncharged)
                    .map(|r| r.size);
                self.forget(tx, &id).then_some((id, size))
            })
            .collect()
    }

    fn put(&mut self, tx: &mut StateTx<'_>, id: [u8; 32], record: BlobRecord) {
        match crate::stored::row(&record) {
            Ok(v) => tx.put_hidden(rows::CBLOB, &id, &v),
            Err(e) => tx.fail(e),
        }
        let visible = self.records.get(&id).is_none_or(|p| {
            p.size != record.size || p.mime != record.mime || p.file.sha256 != record.file.sha256
        });
        if visible {
            self.visible_changes = self.visible_changes.wrapping_add(1);
        }
        // A change of the references alone lists nothing new.
        let relisted =
            (self.records.get(&id)).is_none_or(|p| p.file.segments != record.file.segments);
        if relisted {
            self.unindex_segments(&id);
            self.index_segments(&record);
        }
        track(&mut self.unreferenced, self.records.get(&id), Some(&record));
        let _prev = Arc::make_mut(&mut self.records).insert(id, record);
    }
}

/// Moves the count of unreferenced records by their sender from `old` to `new`.
fn track(count: &mut HashMap<String, usize>, old: Option<&BlobRecord>, new: Option<&BlobRecord>) {
    let sender = |r: &BlobRecord| (r.refs == 0).then(|| r.file.uploader.clone())?;
    if let Some(from) = old.and_then(sender) {
        if let Some(n) = count.get_mut(&from) {
            *n -= 1;
            if *n == 0 {
                let _gone = count.remove(&from);
            }
        }
    }
    if let Some(to) = new.and_then(sender) {
        *count.entry(to).or_default() += 1;
    }
}

/// The keys of a log in `rows::CBLOB`: its rows' prefix and its totals, whether a stream
/// folds into the newest row when it is the same caller and files (`EgressRow::folds`), and
/// whether trimming drops single-file rows before any other.
struct LogKeys {
    rows: &'static [u8],
    totals: &'static [u8],
    folds: bool,
    single_first: bool,
}

const EGRESS_KEYS: LogKeys = LogKeys {
    rows: EGRESS_LOG_KEY,
    totals: EGRESS_TOTALS_KEY,
    folds: true,
    single_first: false,
};
const EXPORT_KEYS: LogKeys = LogKeys {
    rows: EXPORT_LOG_KEY,
    totals: EXPORT_TOTALS_KEY,
    folds: false,
    single_first: true,
};

/// A capped log of streams, oldest first, with the totals trimming does not lower.
#[derive(Clone, Debug, Default)]
pub struct StreamLog {
    pub rows: VecDeque<EgressRow>,
    pub totals: EgressTotals,
}

impl StreamLog {
    /// Appends `row` (its `seq` is set here), dropping the oldest past [`MAX_EGRESS_LOG`] (a
    /// single-file one first where the log asks); into the newest row when it folds and `row` matches.
    fn push(&mut self, tx: &mut StateTx<'_>, keys: &LogKeys, mut row: EgressRow) {
        self.totals.rows += 1;
        self.totals.bytes = self.totals.bytes.saturating_add(row.bytes);
        match crate::stored::row(&self.totals) {
            Ok(v) => tx.put_hidden(rows::CBLOB, keys.totals, &v),
            Err(e) => tx.fail(e),
        }
        if let Some(last) = (self.rows.back_mut()).filter(|l| keys.folds && l.folds(&row)) {
            last.count += row.count;
            last.bytes = last.bytes.saturating_add(row.bytes);
            match crate::stored::row(last) {
                Ok(v) => tx.put_hidden(rows::CBLOB, &log_key(keys.rows, last.seq), &v),
                Err(e) => tx.fail(e),
            }
            return;
        }
        row.seq = self.rows.back().map_or(1, |r| r.seq + 1);
        match crate::stored::row(&row) {
            Ok(v) => tx.put_hidden(rows::CBLOB, &log_key(keys.rows, row.seq), &v),
            Err(e) => tx.fail(e),
        }
        self.rows.push_back(row);
        while self.rows.len() > MAX_EGRESS_LOG {
            let older = self.rows.len() - 1; // the row just pushed is never the one to drop
            let single = (self.rows.iter().take(older)).position(|r| !r.whole);
            let old = match single.filter(|_| keys.single_first) {
                Some(at) => self.rows.remove(at),
                None => self.rows.pop_front(),
            };
            if let Some(old) = old {
                tx.delete_hidden(rows::CBLOB, &log_key(keys.rows, old.seq));
            }
        }
    }

    /// Takes the row or the totals stored at `k`, if it is one of this log's.
    fn read(&mut self, keys: &LogKeys, k: &[u8], v: &[u8]) -> eyre::Result<()> {
        if k == keys.totals {
            self.totals = crate::stored::read(v)
                .map_err(|e| eyre::eyre!("the log's totals are unreadable: {e}"))?;
        }
        if k.len() == keys.rows.len() + 8 && k.starts_with(keys.rows) {
            let row = crate::stored::read::<EgressRow>(v)
                .map_err(|e| eyre::eyre!("a log row is unreadable: {e}"))?;
            self.rows.push_back(row);
        }
        Ok(())
    }

    /// The log with its rows in order, once every stored row was read.
    fn settled(mut self) -> Self {
        self.rows.make_contiguous().sort_by_key(|r| r.seq);
        self
    }
}

/// The key of log row `seq` under `prefix` in `rows::CBLOB`.
fn log_key(prefix: &[u8], seq: u64) -> Vec<u8> {
    let mut key = prefix.to_vec();
    key.extend_from_slice(&seq.to_be_bytes());
    key
}

/// The reference counts `diff` moves on the values `held`, a key written twice counted from its
/// last value.
#[must_use]
pub fn diff_deltas(
    held: impl Fn(&[u8]) -> Option<Vec<u8>>,
    diff: &[crate::app::Write],
) -> BTreeMap<[u8; 32], i64> {
    let mut deltas = BTreeMap::new();
    let mut latest: BTreeMap<&[u8], Option<&[u8]>> = BTreeMap::new();
    for w in diff {
        let key = w.key.0.as_slice();
        let new = w.value.as_ref().map(|v| v.0.as_slice());
        match latest.get(key) {
            Some(prev) => ref_deltas(&mut deltas, *prev, new),
            None => ref_deltas(&mut deltas, held(key).as_deref(), new),
        }
        let _old = latest.insert(key, new);
    }
    deltas
}

/// The reference-count changes of replacing `old` with `new` in one stored value.
pub fn ref_deltas(deltas: &mut BTreeMap<[u8; 32], i64>, old: Option<&[u8]>, new: Option<&[u8]>) {
    for id in old.map(calimero_app_host::blob_refs).unwrap_or_default() {
        *deltas.entry(id).or_default() -= 1;
    }
    for id in new.map(calimero_app_host::blob_refs).unwrap_or_default() {
        *deltas.entry(id).or_default() += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_replaced_moves_its_references() {
        let tagged = |id: u8| {
            calimero_cbor::to_vec(&calimero_cbor::Value::Tag(
                calimero_app_host::BLOB_REF_TAG,
                Box::new(calimero_cbor::Value::Bytes(vec![id; 32])),
            ))
            .unwrap()
        };
        let mut d = BTreeMap::new();
        ref_deltas(&mut d, Some(&tagged(1)), Some(&tagged(2)));
        ref_deltas(&mut d, None, Some(&tagged(2)));
        assert_eq!(d.get(&[1; 32]), Some(&-1));
        assert_eq!(d.get(&[2; 32]), Some(&2));
    }

    #[test]
    fn a_files_content_id_is_read_off_its_segments_whatever_key_its_record_has() {
        let mark = crate::component::FileMark::fixture(3, 10);
        let (_, record) = BlobRecord::sealed(&mark, 0).unwrap();
        assert_eq!(record.file.content_id().as_deref(), Some(mark.id.as_str()));
    }
}
