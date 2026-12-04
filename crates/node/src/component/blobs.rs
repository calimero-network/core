//! A component app's blobs: the host's record of each blob the app holds, kept by
//! references in state (host-tracked retention), and the download grants runs hand out.
//!
//! The bytes live in the cluster's blob store (`Node::store_blob`, spread to a majority,
//! fetched from a peer when missing). An app holds a blob while a stored value refers to it
//! (a `BlobRef`, CBOR tag `calimero_app_host::BLOB_REF_TAG`), plus [`BLOB_IDLE_MS`] after
//! its upload or after its last reference went, so a client can upload and then attach.
//! Every replica counts the references from the diffs it applies and the values they
//! replace, and forgets an idle blob against entry timestamps (never a node's clock), so
//! all replicas agree. The leader then collects the bytes (`Node::collect_blob`, unless
//! another app holds the same content) and logs that it did
//! (`ComponentCmd::BlobsCollected`).
//!
//! The records are host-owned: hidden rows of the group (`rows::CBLOB`) and, in
//! memory, an ordered map shared with runs as their view of the app's blobs.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use calimero_app_host::{BlobHost, BlobInfo};
use calimero_log::{Bytes, GroupState, StateTx};
use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::app::rows;
use crate::component::{parse_hex32, FileMark, RunInputRef};

/// How long a blob nothing refers to is held: after its upload, or after the last value
/// referring to it was overwritten or deleted.
pub const BLOB_IDLE_MS: u64 = 60 * 60 * 1_000;
/// Idle blobs one entry forgets at most; the rest go with later entries.
pub const BLOB_EXPIRY_STEP: usize = 256;
/// Blobs one component app holds at most; an upload past it is refused.
pub const MAX_COMPONENT_BLOBS: usize = 100_000;
/// Refs one app may leave unreferenced in another before its next delivery is refused.
pub const MAX_UNREFERENCED_PER_SOURCE: usize = 256;
/// Apps one record may name as the origin of its bytes.
pub const MAX_REF_SOURCES: usize = 64;
/// Bytes of the plain blobs one component app holds at most; an upload past it is refused
/// `429 QUOTA_EXCEEDED`. Uploads are also charged to the payer's file quota.
pub const MAX_APP_BLOB_BYTES: u64 = 10 * 1024 * 1024 * 1024;
/// Forgotten blobs whose bytes wait for the leader to collect them; past it the oldest are
/// dropped from the queue (their bytes stay in the store until the owner's delete).
pub const MAX_COLLECT_QUEUE: usize = 4_096;
/// Bytes of a blob's content type.
pub const MAX_BLOB_MIME_BYTES: usize = 127;
/// Bytes of a grant a download presents (`<expires_ms>.<epoch>.<base64url HMAC>` is 75 at most);
/// a longer one is refused before it is parsed.
pub const MAX_GRANT_BYTES: usize = 128;
/// Blobs one `BlobsCollected` entry names at most.
pub const COLLECT_BATCH: usize = 64;
/// What a file whose run scope is gone answers, from a read or a run's input.
pub const LOST_IN_RESTORE: &str = "the file is lost: it went with its pipeline run";

/// Key of the app's epoch floor in `rows::CBLOB`; a blob id is 32 bytes, so it never collides.
pub(crate) const FLOOR_KEY: &[u8] = b"floor";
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
    /// Set for a sealed file: what opening it needs beyond the ciphertext.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<FileSeal>,
    /// Set for a plain blob made by publishing a compute output: its size is charged to the
    /// file quota, which collecting it releases.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub charged: bool,
    /// How many times the owner revoked the grants of a published blob: a grant names the
    /// count it was made under, and one made under another no longer holds.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub epoch: u32,
    /// Set for a plain blob uploaded once the cluster meters uploads
    /// ([`Feature::MeteredBlobs`](crate::system::cluster_version::Feature::MeteredBlobs)): its
    /// size is charged to the file quota, which forgetting it releases.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub metered: bool,
}

/// Whether recording a ref that names `sources` would give the file in `records` more origins
/// than [`MAX_REF_SOURCES`].
#[must_use]
pub fn sources_overflow(records: &Blobs, id: &[u8; 32], sources: &[String]) -> bool {
    let held = records
        .get(id)
        .and_then(|r| r.file.as_ref())
        .map_or(&[][..], |f| &f.sources[..]);
    held.iter().chain(sources).collect::<BTreeSet<_>>().len() > MAX_REF_SOURCES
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
            .and_then(|r| r.file.as_ref())?;
        taint.extend(seal.sources.iter().cloned());
    }
    let taint: Vec<String> = taint.into_iter().collect();
    let over = taint.len() > MAX_REF_SOURCES
        || (outputs.iter().filter_map(|o| parse_hex32(&o.id)))
            .any(|id| sources_overflow(records, &id, &taint));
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

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl BlobRecord {
    /// The mark of the sealed file this record names as `id`, as an xcall carries it.
    #[must_use]
    pub fn mark(&self, id: &[u8; 32]) -> Option<FileMark> {
        let seal = self.file.as_ref()?;
        Some(FileMark {
            id: hex::encode(id),
            size: self.size,
            sha256: seal.sha256.clone(),
            segments: seal.segments.clone(),
            scope: None,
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
            file: Some(FileSeal {
                sha256: mark.sha256.clone(),
                segments: mark.segments.clone(),
                output: false,
                log: false,
                held: false,
                final_refs: 0,
                uploader: None,
                content_type: mark.content_type.clone(),
                scope: mark.scope.clone(),
                sources: Vec::new(),
            }),
            charged: false,
            epoch: 0,
            metered: false,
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
    /// Set once the file is an input or a non-final output of a pipeline run that started under
    /// `Feature::FinalOutputsOnly`. It stays set; [`Self::leaves`] says whether the file may
    /// still leave the app.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// How many pipeline run records name the file as a final output. While one does, a held
    /// file may still leave: a run's final output is not hidden by another run's use of it.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub final_refs: u32,
    /// The account that uploaded the file, as the authenticated upload route saw it; none for a
    /// file a call or a run made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    /// The pipeline run the file goes with: no backup, restore point or recovery file carries
    /// its bytes, so once the nodes delete them it is gone everywhere
    /// ([Run-scoped files](https://calimero-network.github.io/core/protocol/blobs/#run-scoped-files)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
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
    /// held output, and another caller's held upload, are never an input, so no pipeline passes
    /// them on as a final output.
    ///
    /// `own_outputs`: a file is named by its bytes, so a run's output can be a file the caller
    /// uploaded (a step that writes its input back out); with it set, that upload stays the
    /// caller's to name, as it has the bytes already. Without it (a `pipelineStart` logged
    /// before `Feature::OwnUploadsAsInputs`) any run output is refused, as it was.
    #[must_use]
    pub fn named_by(&self, uploaders: &[&str], own_outputs: bool) -> bool {
        self.leaves()
            || ((own_outputs || !self.output)
                && self
                    .uploader
                    .as_deref()
                    .is_some_and(|u| uploaders.contains(&u)))
    }

    /// Whether the file may be listed, exported or published: no pipeline run holds it, or some
    /// run's record names it a final output.
    #[must_use]
    pub fn leaves(&self) -> bool {
        !self.held || self.final_refs > 0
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
    /// Above the epoch of every grantable blob forgotten so far: a record made again starts
    /// here, so a grant of a forgotten blob never holds for its successor.
    floor: u32,
    /// The unreferenced records by the account that sent them: rebuilt from the records on load.
    unreferenced: HashMap<String, usize>,
    /// The segments the files list, by hash, to how many times they are listed (a file is named
    /// by its content, so files may share a segment): rebuilt from the records on load.
    segments: HashMap<String, usize>,
    /// Counts the changes a view can see through `blobs_info` (a blob made or forgotten, or
    /// its size, type or hash changed; not its reference count): live views that read a
    /// blob's metadata run again when it moves.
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

    /// Whether `id` is a file that goes with a pipeline run.
    #[must_use]
    pub fn is_scoped(&self, id: &[u8; 32]) -> bool {
        self.records
            .get(id)
            .and_then(|r| r.file.as_ref())
            .is_some_and(|f| f.scope.is_some())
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
        for hash in record.file.iter().flat_map(|f| &f.segments) {
            *self.segments.entry(hash.clone()).or_default() += 1;
        }
    }

    fn unindex_segments(&mut self, id: &[u8; 32]) {
        let Some(file) = self.records.get(id).and_then(|r| r.file.as_ref()) else {
            return;
        };
        for hash in &file.segments {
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
        let mut floor = 0;
        let mut egress = None;
        let (mut egress_log, mut export_log) = (StreamLog::default(), StreamLog::default());
        state.scan_hidden(rows::CBLOB, |k, v| {
            if k == FLOOR_KEY {
                floor = crate::stored::read(v)
                    .map_err(|e| eyre::eyre!("the blob epoch floor is unreadable: {e}"))?;
            }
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
        for hash in records
            .values()
            .flat_map(|r| r.file.iter().flat_map(|f| &f.segments))
        {
            *self.segments.entry(hash.clone()).or_default() += 1;
        }
        self.records = Arc::new(records);
        self.floor = floor;
        self.egress = egress;
        self.egress_log = egress_log.settled();
        self.export_log = export_log.settled();
        Ok(())
    }

    /// Record an upload at `ts_ms`. A blob the app already holds keeps its references; an
    /// idle one is held [`BLOB_IDLE_MS`] from now. Refused (`None`) past
    /// [`MAX_COMPONENT_BLOBS`] or when `id` is a sealed file. With `metered`, the uploader
    /// charged its size to the quota: answers whether this record took that charge, which it
    /// does unless the blob already held one (the uploader then gives it back).
    pub fn upload(
        &mut self,
        tx: &mut StateTx<'_>,
        id: [u8; 32],
        size: u64,
        mime: &str,
        ts_ms: u64,
        metered: bool,
    ) -> Option<bool> {
        let prev = self.records.get(&id).cloned();
        if prev.as_ref().is_some_and(|p| p.file.is_some()) {
            return None;
        }
        if prev.is_none() && self.records.len() >= MAX_COMPONENT_BLOBS {
            return None;
        }
        let held_charge = prev.as_ref().is_some_and(|p| p.charged || p.metered);
        let refs = prev.as_ref().map_or(0, |p| p.refs);
        if let Some(p) = &prev {
            if p.refs == 0 {
                let _was = self.idle.remove(&(p.idle_since_ms, id));
            }
        }
        let record = BlobRecord {
            size,
            mime: mime.to_owned(),
            refs,
            idle_since_ms: ts_ms,
            file: None,
            charged: prev.as_ref().is_some_and(|p| p.charged),
            epoch: prev.as_ref().map_or(self.floor, |p| p.epoch),
            metered: prev.as_ref().is_some_and(|p| p.metered) || (metered && !held_charge),
        };
        if refs == 0 {
            let _new = self.idle.insert((ts_ms, id));
        }
        self.put(tx, id, record);
        Some(metered && !held_charge)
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
        self.add_sealed(tx, mark, ts_ms, false, sources, |_| {});
    }

    /// [`Self::add_file`] for a file `uploader` uploaded.
    pub fn add_uploaded(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        uploader: Option<String>,
    ) {
        self.add_sealed(tx, mark, ts_ms, false, &[], |seal| {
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
        self.add_sealed(tx, mark, ts_ms, false, sources, |seal| {
            seal.uploader = Some(uploader);
        });
    }

    /// [`Self::add_file`] for an output of a done compute run: the file may be published.
    pub fn add_output(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        sources: &[String],
    ) {
        self.add_sealed(tx, mark, ts_ms, true, sources, |seal| seal.output = true);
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

    /// Holds the sealed file `id` inside the pipeline run that reads or made it, for good.
    pub fn hold(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32]) {
        let Some(mut record) = self.records.get(id).cloned() else {
            return;
        };
        match record.file.as_mut() {
            Some(seal) if !seal.held => seal.held = true,
            _ => return,
        }
        self.put(tx, *id, record);
    }

    /// Adds `delta` to the count of run records that name the sealed file `id` a final output;
    /// whether the app holds the file.
    pub fn count_final(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32], delta: i64) -> bool {
        let Some(mut record) = self.records.get(id).cloned() else {
            return false;
        };
        let Some(seal) = record.file.as_mut() else {
            return false;
        };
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
        self.add_sealed(tx, mark, ts_ms, false, sources, |seal| seal.log = true);
    }

    /// `keep_scope`: the mark's run scope is taken, which only a path that judged it may do.
    fn add_sealed(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        keep_scope: bool,
        sources: &[String],
        tag: impl FnOnce(&mut FileSeal),
    ) {
        let Some((id, mut record)) = BlobRecord::sealed(mark, ts_ms) else {
            return;
        };
        if let (false, Some(file)) = (keep_scope, record.file.as_mut()) {
            file.scope = None;
        }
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
            let Some(mut kept) = prev.file.is_some().then(|| prev.clone()) else {
                return;
            };
            if let Some(seal) = kept.file.as_mut() {
                let first = seal.uploader.take();
                tag(seal);
                seal.uploader = first.or(seal.uploader.take());
                add_sources(seal, &sources);
                // The same bytes marked outside a run's scope (an upload, a final output) are
                // the app's own from now on: a file stays run-scoped only while every mark is.
                if record.file.as_ref().is_none_or(|f| f.scope.is_none()) {
                    seal.scope = None;
                }
            }
            if kept.refs == 0 && kept.idle_since_ms < ts_ms {
                let _was = self.idle.remove(&(kept.idle_since_ms, id));
                kept.idle_since_ms = ts_ms;
                let _new = self.idle.insert((ts_ms, id));
            }
            let prev = &self.records[&id];
            if kept != *prev {
                self.put(tx, id, kept);
            }
            return;
        }
        if let Some(seal) = record.file.as_mut() {
            tag(seal);
            seal.sources = sources;
        }
        let _new = self.idle.insert((ts_ms, id));
        self.put(tx, id, record);
    }

    /// The sealed file `id` is an output of a done compute run, and its plaintext is `sha256`
    /// of `size` bytes.
    #[must_use]
    pub fn is_output_of(&self, id: &[u8; 32], sha256: &[u8; 32], size: u64) -> bool {
        self.records.get(id).is_some_and(|r| {
            r.size == size
                && r.file.as_ref().is_some_and(|f| {
                    f.output && f.leaves() && f.sources.is_empty() && f.sha256.0 == sha256
                })
        })
    }

    /// Record the plain blob a published output made, charged and idle from `ts_ms`; one the app
    /// already holds stays as it is. Past [`MAX_COMPONENT_BLOBS`] too: the guest was told it exists.
    pub fn add_published(&mut self, tx: &mut StateTx<'_>, id: [u8; 32], size: u64, ts_ms: u64) {
        if self.records.contains_key(&id) {
            return;
        }
        let record = BlobRecord {
            size,
            mime: "application/octet-stream".to_owned(),
            refs: 0,
            idle_since_ms: ts_ms,
            file: None,
            charged: true,
            epoch: self.floor,
            metered: false,
        };
        let _new = self.idle.insert((ts_ms, id));
        self.put(tx, id, record);
    }

    /// The owner deletes a blob: [`Self::forget`], except a sealed file, which only the
    /// retention rules forget. Answers the bytes it had charged to the quota, if it held it.
    pub fn forget_blob(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32]) -> Option<u64> {
        let r = self.records.get(id).filter(|r| r.file.is_none())?;
        let charged = if r.charged || r.metered { r.size } else { 0 };
        self.forget(tx, id).then_some(charged)
    }

    /// Invalidates the grants made so far for the published blob `id`; the reason it cannot.
    pub fn revoke(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32]) -> Result<(), &'static str> {
        let mut r = (self.records.get(id))
            .filter(|r| r.charged)
            .cloned()
            .ok_or("no such published blob")?;
        r.epoch = r.epoch.checked_add(1).ok_or("no revocation left")?;
        self.put(tx, *id, r);
        Ok(())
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
        let next = prev.epoch.checked_add(1).filter(|n| *n > self.floor);
        if let (None, Some(next)) = (&prev.file, next) {
            self.floor = next;
            match crate::stored::row(&self.floor) {
                Ok(v) => tx.put_hidden(rows::CBLOB, FLOOR_KEY, &v),
                Err(e) => tx.fail(e),
            }
        }
        true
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
    /// returns them, with the size of each that was charged to the quota (a sealed file, a
    /// published blob or a metered upload) and the segments of a sealed file.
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
                let record = self.records.get(&id);
                let charged = record
                    .and_then(|r| (r.file.is_some() || r.charged || r.metered).then_some(r.size));
                self.forget(tx, &id).then_some((id, charged))
            })
            .collect()
    }

    /// Make the sealed file `id` go with run `scope`: only an upload nothing refers to that is
    /// still the app's own; a file the app also uses, or any run's output, stays the app's.
    /// Whether it moved.
    pub fn rescope(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32], scope: &str) -> bool {
        let Some(mut record) = self.records.get(id).cloned() else {
            return false;
        };
        match record.file.as_mut() {
            Some(f)
                if record.refs == 0
                    && f.scope.is_none()
                    && !f.log
                    && !f.output
                    && !f.held
                    && f.final_refs == 0 =>
            {
                f.scope = Some(scope.to_owned());
            }
            _ => return false,
        }
        self.put(tx, *id, record);
        true
    }

    fn put(&mut self, tx: &mut StateTx<'_>, id: [u8; 32], record: BlobRecord) {
        match crate::stored::row(&record) {
            Ok(v) => tx.put_hidden(rows::CBLOB, &id, &v),
            Err(e) => tx.fail(e),
        }
        let visible = self.records.get(&id).is_none_or(|p| {
            p.size != record.size
                || p.mime != record.mime
                || p.file.as_ref().map(|f| &f.sha256) != record.file.as_ref().map(|f| &f.sha256)
        });
        if visible {
            self.visible_changes = self.visible_changes.wrapping_add(1);
        }
        self.unindex_segments(&id);
        self.index_segments(&record);
        track(&mut self.unreferenced, self.records.get(&id), Some(&record));
        let _prev = Arc::make_mut(&mut self.records).insert(id, record);
    }
}

/// Moves the count of unreferenced records by their sender from `old` to `new`.
fn track(count: &mut HashMap<String, usize>, old: Option<&BlobRecord>, new: Option<&BlobRecord>) {
    let sender = |r: &BlobRecord| {
        let seal = r.file.as_ref().filter(|_| r.refs == 0)?;
        seal.uploader.clone()
    };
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

/// The keys of a log in `rows::CBLOB`: its rows' prefix and its totals, and whether a stream
/// folds into the newest row when it is the same caller and files (`EgressRow::folds`).
struct LogKeys {
    rows: &'static [u8],
    totals: &'static [u8],
    folds: bool,
}

const EGRESS_KEYS: LogKeys = LogKeys {
    rows: EGRESS_LOG_KEY,
    totals: EGRESS_TOTALS_KEY,
    folds: true,
};
const EXPORT_KEYS: LogKeys = LogKeys {
    rows: EXPORT_LOG_KEY,
    totals: EXPORT_TOTALS_KEY,
    folds: false,
};

/// A capped log of streams, oldest first, with the totals trimming does not lower.
#[derive(Clone, Debug, Default)]
pub struct StreamLog {
    pub rows: VecDeque<EgressRow>,
    pub totals: EgressTotals,
}

impl StreamLog {
    /// Appends `row` (its `seq` is set here), dropping the oldest past [`MAX_EGRESS_LOG`]; into
    /// the newest row instead when the log folds and `row` is the same caller and files.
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
            if let Some(old) = self.rows.pop_front() {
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

/// The reference-count changes of replacing `old` with `new` in one stored value.
pub fn ref_deltas(deltas: &mut BTreeMap<[u8; 32], i64>, old: Option<&[u8]>, new: Option<&[u8]>) {
    for id in old.map(calimero_app_host::blob_refs).unwrap_or_default() {
        *deltas.entry(id).or_default() -= 1;
    }
    for id in new.map(calimero_app_host::blob_refs).unwrap_or_default() {
        *deltas.entry(id).or_default() += 1;
    }
}

/// The key download grants are MACed with: HMAC of K_c over a fixed label, so every node of
/// the cluster checks a grant any of them handed out.
#[must_use]
pub fn grant_key(cluster_key: &[u8; 32]) -> [u8; 32] {
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, cluster_key),
        b"calimero.blob-grants.v1",
    );
    let mut out = [0; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn grant_message(app_id: &str, id: &[u8; 32], expires_ms: u64, epoch: u32) -> Vec<u8> {
    let epoch = if epoch == 0 {
        String::new()
    } else {
        format!("|{epoch}")
    };
    format!("{app_id}|{}|{expires_ms}{epoch}", hex::encode(id)).into_bytes()
}

/// A grant to download blob `id` of `app_id` until `expires_ms` (app time) under revocation
/// count `epoch`: `<expires_ms>[.<epoch>].<base64url HMAC>`, the epoch only when above zero.
#[must_use]
pub fn grant_token(
    key: &[u8; 32],
    app_id: &str,
    id: &[u8; 32],
    expires_ms: u64,
    epoch: u32,
) -> String {
    let mac = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key),
        &grant_message(app_id, id, expires_ms, epoch),
    );
    let mac = calimero_identity::b64url(mac.as_ref());
    if epoch == 0 {
        format!("{expires_ms}.{mac}")
    } else {
        format!("{expires_ms}.{epoch}.{mac}")
    }
}

/// The revocation count `token` was made under, if it grants blob `id` of `app_id` at
/// `now_ms` (app time); the caller compares it with the blob's current count.
#[must_use]
pub fn grant_epoch(
    key: &[u8; 32],
    app_id: &str,
    id: &[u8; 32],
    token: &str,
    now_ms: u64,
) -> Option<u32> {
    if token.len() > MAX_GRANT_BYTES {
        return None;
    }
    let mut parts = token.split('.');
    let expires_ms = parts.next()?.parse::<u64>().ok()?;
    let (epoch, mac) = match (parts.next()?, parts.next()) {
        (mac, None) => (0, mac),
        (epoch, Some(mac)) => (epoch.parse::<u32>().ok().filter(|e| *e > 0)?, mac),
    };
    if parts.next().is_some() || now_ms > expires_ms {
        return None;
    }
    let mac = calimero_identity::from_b64url(mac).ok()?;
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, key),
        &grant_message(app_id, id, expires_ms, epoch),
        &mac,
    )
    .ok()
    .map(|()| epoch)
}

/// What a run sees of the app's blobs: the replica's records at the state it reads.
pub struct RunBlobs {
    pub app_id: String,
    pub records: Blobs,
    pub key: [u8; 32],
}

impl BlobHost for RunBlobs {
    fn info(&self, id: &[u8; 32]) -> Option<BlobInfo> {
        self.records.get(id).map(|r| BlobInfo {
            size: r.size,
            sha256: r
                .file
                .as_ref()
                .map_or_else(|| id.to_vec(), |f| f.sha256.0.clone()),
            mime: r.mime.clone(),
        })
    }

    fn grant(&self, id: &[u8; 32], expires_ms: u64) -> String {
        let epoch = self.records.get(id).map_or(0, |r| r.epoch);
        grant_token(&self.key, &self.app_id, id, expires_ms, epoch)
    }

    fn published(&self, id: &[u8; 32]) -> bool {
        self.records.get(id).is_some_and(|r| r.charged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_holds_for_its_blob_and_app_until_it_expires() {
        let key = grant_key(&[1; 32]);
        let t = grant_token(&key, "app", &[2; 32], 1_000, 0);
        let epoch = |key, app, id: &[u8; 32], t: &str, now| grant_epoch(key, app, id, t, now);
        assert_eq!(epoch(&key, "app", &[2; 32], &t, 1_000), Some(0));
        assert_eq!(epoch(&key, "app", &[2; 32], &t, 1_001), None, "expired");
        assert_eq!(epoch(&key, "other", &[2; 32], &t, 0), None, "another app");
        assert_eq!(epoch(&key, "app", &[3; 32], &t, 0), None, "another blob");
        let forged = t.replacen("1000", "9000", 1);
        assert_eq!(
            epoch(&key, "app", &[2; 32], &forged, 0),
            None,
            "moved expiry"
        );
        assert_eq!(
            epoch(&grant_key(&[9; 32]), "app", &[2; 32], &t, 0),
            None,
            "another cluster"
        );
    }

    #[test]
    fn a_grant_names_the_revocation_count_it_was_made_under() {
        let key = grant_key(&[1; 32]);
        let old = grant_token(&key, "app", &[2; 32], 1_000, 0);
        let new = grant_token(&key, "app", &[2; 32], 1_000, 3);
        assert_eq!(grant_epoch(&key, "app", &[2; 32], &old, 0), Some(0));
        assert_eq!(grant_epoch(&key, "app", &[2; 32], &new, 0), Some(3));
        let mac = new.rsplit('.').next().unwrap();
        for forged in [
            format!("1000.4.{mac}"),
            format!("1000.0.{mac}"),
            format!("1000.{mac}"),
        ] {
            assert_eq!(
                grant_epoch(&key, "app", &[2; 32], &forged, 0),
                None,
                "{forged}"
            );
        }
        assert_eq!(
            grant_epoch(&key, "app", &[2; 32], &format!("{new}.x"), 0),
            None
        );
    }

    #[test]
    fn a_run_sees_a_file_with_its_plaintext_hash_and_no_content_type() {
        let mut records = BTreeMap::new();
        let record = |file| BlobRecord {
            size: 5,
            mime: if file {
                String::new()
            } else {
                "text/plain".into()
            },
            refs: 1,
            idle_since_ms: 0,
            file: file.then(|| FileSeal {
                content_type: None,
                sha256: Bytes(vec![9; 32]),
                segments: vec![hex::encode([7; 32])],
                output: false,
                log: false,
                held: false,
                final_refs: 0,
                uploader: None,
                scope: None,
                sources: Vec::new(),
            }),
            charged: false,
            epoch: 0,
            metered: false,
        };
        let _ = records.insert([1; 32], record(true));
        let _ = records.insert([2; 32], record(false));
        let run = RunBlobs {
            app_id: "app".into(),
            records: Arc::new(records),
            key: [0; 32],
        };
        let file = run.info(&[1; 32]).unwrap();
        assert_eq!(
            (file.size, file.sha256, file.mime),
            (5, vec![9; 32], String::new())
        );
        let blob = run.info(&[2; 32]).unwrap();
        assert_eq!((blob.sha256, blob.mime), (vec![2; 32], "text/plain".into()));
        assert!(run.info(&[3; 32]).is_none());
    }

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
}
