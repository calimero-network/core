//! A component app's files: the host's record of each file the app holds, kept by
//! references in state (host-tracked retention). Files are an app's only bytes
//! ([Files](https://calimero-network.github.io/core/protocol/blobs/)).
//!
//! The bytes live on the app's replicas as segments (`node/component/files.rs`). An app holds
//! a file while a stored value refers to it (a `BlobRef`, CBOR tag
//! `calimero_app_host::BLOB_REF_TAG`), plus [`BLOB_IDLE_MS`] after it was made or uploaded or
//! after its last reference went, so a client can upload and then attach. Every replica counts
//! the references from the diffs it applies and the values they replace, and forgets an idle
//! file against entry timestamps (never a node's clock), so all replicas agree. The leader then
//! releases its quota and logs that it did (`ComponentCmd::BlobsCollected`); every node's sweep
//! deletes segments no file lists (`node/segments.rs`).
//!
//! The records are host-owned: hidden rows of the group (`rows::CBLOB`) and, in
//! memory, an ordered map shared with runs as their view of the app's files.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use calimero_log::{Bytes, GroupState, StateTx};
use serde::{Deserialize, Serialize};

use crate::app::rows;
use crate::component::FileMark;

/// How long a file nothing refers to is held: after it was made or uploaded, or after the last
/// value referring to it was overwritten or deleted.
pub const BLOB_IDLE_MS: u64 = 60 * 60 * 1_000;
/// Idle files one entry forgets at most; the rest go with later entries.
pub const BLOB_EXPIRY_STEP: usize = 256;
/// Files one component app holds at most; an upload past it is refused.
pub const MAX_COMPONENT_BLOBS: usize = 100_000;
/// Forgotten files whose quota waits for the leader to release it; past it the oldest are
/// dropped from the queue.
pub const MAX_COLLECT_QUEUE: usize = 4_096;
/// Files one `BlobsCollected` entry names at most.
pub const COLLECT_BATCH: usize = 64;
/// What a file whose run scope is gone answers, from a read or a run's input.
pub const LOST_IN_RESTORE: &str = "the file is lost: it went with its pipeline run";

/// Key of the owner's switch of the app's file grants in `rows::CBLOB` ([`GrantsSwitch`]).
pub(crate) const GRANTS_KEY: &[u8] = b"grants";
/// Prefix of an export log row's key in `rows::CBLOB`, before its sequence number (8 bytes,
/// big-endian): 14 bytes, never a blob id.
pub(crate) const EXPORT_KEY: &[u8] = b"export";
/// Rows of an app's export log; a row past it drops the oldest
/// ([The export log](https://calimero-network.github.io/core/protocol/blobs/#the-export-log)).
pub const MAX_EXPORT_LOG: usize = 1_000;
/// Bytes of who took a file out, as a row names it (`account:<id>`, `key:<id>`, `public`).
pub const MAX_EXPORTER_BYTES: usize = 160;

/// The owner's switch of the app's file grants: while `off`, no export grant a run made is
/// honoured and no approved public file is served; the members' own exports go on
/// ([Turning grants off](https://calimero-network.github.io/core/protocol/blobs/#turning-grants-off)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantsSwitch {
    pub off: bool,
    /// `account:<id>` of the person who set it, with a passkey.
    pub by: String,
    /// When they set it (the entry's time).
    pub at_ms: u64,
}

/// One row of an app's export log: a file taken out with an export grant (`count` 1), or the
/// public reads of one file one node served over a span (`by` `public`)
/// ([The export log](https://calimero-network.github.io/core/protocol/blobs/#the-export-log)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRow {
    /// Its place in the app's log, from 1.
    pub seq: u64,
    /// The file's id (hex).
    pub id: String,
    /// `account:<id>` or `key:<id>`, the grant's holder; `public` for anonymous reads.
    pub by: String,
    /// Exports the row counts.
    pub count: u64,
    /// The first of them (a node's time); the row's entry time for a grant.
    pub first_ms: u64,
    /// When the row was logged (the entry's time).
    pub at_ms: u64,
}

/// What the host records of one of a component app's files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobRecord {
    pub size: u64,
    /// Its content type, empty for none (also the seal's `content_type`).
    pub mime: String,
    /// Stored values referring to it.
    pub refs: u64,
    /// When it became unreferenced (its making, or its last reference going); meaningless
    /// while `refs > 0`.
    pub idle_since_ms: u64,
    /// Its content's hash and segments.
    pub file: FileSeal,
}

impl BlobRecord {
    /// The mark of the file this record names as `id`, as an xcall carries it
    /// ([Files in xcalls](https://calimero-network.github.io/core/protocol/xcall/#files-in-xcalls)).
    #[must_use]
    pub fn mark(&self, id: &[u8; 32]) -> FileMark {
        FileMark {
            id: hex::encode(id),
            size: self.size,
            sha256: self.file.sha256.clone(),
            segments: self.file.segments.clone(),
            // The receiver holds it as its own: never inside a run of the sender's.
            scope: None,
            content_type: self.file.content_type.clone(),
        }
    }

    /// The record of the file `mark` names, unreferenced and idle from `ts_ms`, and its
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
                public: None,
                content_type: mark.content_type.clone(),
                scope: mark.scope.clone(),
            },
        };
        Some((id, record))
    }
}

/// A file's content: its hash and its segments, and what was recorded of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSeal {
    /// SHA-256 of the content.
    pub sha256: Bytes,
    /// Hex SHA-256 of each segment, in order.
    pub segments: Vec<String>,
    /// Set when the file is an output of a done compute run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output: bool,
    /// Set when the file is the module log of a run attempt: read only through the app's file
    /// gate, never an input of a run.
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
    /// Set once a run asked that the file be readable by anyone; approved once a person did
    /// ([Public files](https://calimero-network.github.io/core/protocol/blobs/#public-files)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<PublicState>,
    /// The content type the file was first made or uploaded with (also the record's `mime`);
    /// none for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// A file's public read: asked for by a run, approved by a person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicState {
    /// When a run asked (its entry's time).
    pub requested_ms: u64,
    /// `account:<id>` of the person who approved it; none while the request is pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    /// When they approved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_ms: Option<u64>,
}

impl PublicState {
    /// Whether a person approved it: only then does anyone read the file.
    #[must_use]
    pub fn approved(&self) -> bool {
        self.approved_by.is_some()
    }
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

impl FileSeal {
    /// Whether a caller whose uploads are recorded under any of `uploaders` may name the file as
    /// an input of a new run: any file that may leave, or a held upload of its own. Another run's
    /// held output, and another caller's held upload, are never an input, so no pipeline passes
    /// them on as a final output.
    #[must_use]
    pub fn named_by(&self, uploaders: &[&str]) -> bool {
        self.leaves()
            || (!self.output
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

/// A file forgotten by retention: its id and the quota it held.
pub type Expired = ([u8; 32], u64);

/// A component app's files, by id.
pub type Blobs = Arc<BTreeMap<[u8; 32], BlobRecord>>;

/// The app's files on a replica: the records, and the unreferenced ones by the time they
/// became so (rebuilt from the records on load).
#[derive(Clone, Debug, Default)]
pub struct BlobTable {
    pub records: Blobs,
    idle: BTreeSet<(u64, [u8; 32])>,
    /// The segments the files list, by hash, to how many times they are listed (a file is named
    /// by its content, so files may share a segment): rebuilt from the records on load.
    segments: HashMap<String, usize>,
    /// The owner's switch of the app's file grants; none until first set (grants on).
    pub grants: Option<GrantsSwitch>,
    /// The app's export log, oldest first, at most [`MAX_EXPORT_LOG`] rows.
    pub exports: VecDeque<ExportRow>,
    /// Counts the changes a view can see through `blobs_info` (a blob made or forgotten, or
    /// its size, type or hash changed; not its reference count): live views that read a
    /// blob's metadata run again when it moves.
    pub visible_changes: u64,
}

impl BlobTable {
    /// Whether the owner turned the app's file grants off.
    #[must_use]
    pub fn grants_off(&self) -> bool {
        self.grants.as_ref().is_some_and(|g| g.off)
    }

    /// A person set the app's file grants on or off.
    pub fn set_grants(&mut self, tx: &mut StateTx<'_>, switch: GrantsSwitch) {
        match serde_json::to_vec(&switch) {
            Ok(v) => tx.put_hidden(rows::CBLOB, GRANTS_KEY, &v),
            Err(e) => tx.fail(e),
        }
        self.grants = Some(switch);
    }

    /// Append a row to the export log (its `seq` is set here), dropping the oldest past
    /// [`MAX_EXPORT_LOG`].
    pub fn log_export(&mut self, tx: &mut StateTx<'_>, mut row: ExportRow) {
        row.seq = self.exports.back().map_or(1, |r| r.seq + 1);
        match serde_json::to_vec(&row) {
            Ok(v) => tx.put_hidden(rows::CBLOB, &export_key(row.seq), &v),
            Err(e) => tx.fail(e),
        }
        self.exports.push_back(row);
        while self.exports.len() > MAX_EXPORT_LOG {
            if let Some(old) = self.exports.pop_front() {
                tx.delete_hidden(rows::CBLOB, &export_key(old.seq));
            }
        }
    }

    /// Whether `id` is a file that goes with a pipeline run.
    #[must_use]
    pub fn is_scoped(&self, id: &[u8; 32]) -> bool {
        self.records.get(id).is_some_and(|r| r.file.scope.is_some())
    }

    /// Whether a file of the app lists segment `hash`.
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
            *self.segments.entry(hash.clone()).or_default() += 1;
        }
    }

    fn unindex_segments(&mut self, id: &[u8; 32]) {
        let Some(file) = self.records.get(id).map(|r| &r.file) else {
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
        let mut grants = None;
        let mut exports = BTreeMap::new();
        state.scan_hidden(rows::CBLOB, |k, v| {
            if k == GRANTS_KEY {
                grants = Some(
                    serde_json::from_slice(v)
                        .map_err(|e| eyre::eyre!("the file grants switch is unreadable: {e}"))?,
                );
            }
            if k.len() == EXPORT_KEY.len() + 8 && k.starts_with(EXPORT_KEY) {
                let row = serde_json::from_slice::<ExportRow>(v)
                    .map_err(|e| eyre::eyre!("an export log row is unreadable: {e}"))?;
                let _prev = exports.insert(row.seq, row);
            }
            if let Ok(id) = <[u8; 32]>::try_from(k) {
                let r = crate::stored::read::<BlobRecord>(v)
                    .map_err(|e| eyre::eyre!("a file record is unreadable: {e}"))?;
                let _prev = records.insert(id, r);
            }
            Ok(true)
        })?;
        self.idle = records
            .iter()
            .filter(|(_, r)| r.refs == 0)
            .map(|(id, r)| (r.idle_since_ms, *id))
            .collect();
        self.segments = HashMap::new();
        for hash in records.values().flat_map(|r| &r.file.segments) {
            *self.segments.entry(hash.clone()).or_default() += 1;
        }
        self.records = Arc::new(records);
        self.grants = grants;
        self.exports = exports.into_values().collect();
        Ok(())
    }

    /// A run asked that file `id` be public (`public`), or made it private again: a request
    /// is recorded once (a request for a file already approved or pending changes nothing),
    /// making it private drops a request and an approval. Whether the app holds the file.
    pub fn set_public_request(
        &mut self,
        tx: &mut StateTx<'_>,
        id: &[u8; 32],
        public: bool,
        ts_ms: u64,
    ) -> bool {
        let Some(mut record) = self.records.get(id).cloned() else {
            return false;
        };
        let seal = &mut record.file;
        let changed = match (public, &seal.public) {
            (true, None) => {
                seal.public = Some(PublicState {
                    requested_ms: ts_ms,
                    approved_by: None,
                    approved_ms: None,
                });
                true
            }
            (false, Some(_)) => {
                seal.public = None;
                true
            }
            _ => false,
        };
        if changed {
            self.put(tx, *id, record);
        }
        true
    }

    /// A person approved the pending request to make file `id` public. Whether there was one.
    pub fn approve_public(
        &mut self,
        tx: &mut StateTx<'_>,
        id: &[u8; 32],
        by: String,
        ts_ms: u64,
    ) -> bool {
        let Some(mut record) = self.records.get(id).cloned() else {
            return false;
        };
        let Some(state) = record.file.public.as_mut() else {
            return false;
        };
        if state.approved() {
            return false;
        }
        state.approved_by = Some(by);
        state.approved_ms = Some(ts_ms);
        self.put(tx, *id, record);
        true
    }

    /// Whether file `id` is approved for anyone to read.
    #[must_use]
    pub fn is_public(&self, id: &[u8; 32]) -> bool {
        self.records
            .get(id)
            .and_then(|r| r.file.public.as_ref())
            .is_some_and(PublicState::approved)
    }

    /// Record a file an entry finished, unreferenced: held [`BLOB_IDLE_MS`] from `ts_ms` unless
    /// a value stored by the same entry or a later one refers to it. Not bounded by
    /// [`MAX_COMPONENT_BLOBS`]: the guest was already told it exists.
    pub fn add_file(&mut self, tx: &mut StateTx<'_>, mark: &FileMark, ts_ms: u64) {
        self.add_sealed(tx, mark, ts_ms, false, |_| {});
    }

    /// [`Self::add_file`] for a file `uploader` uploaded.
    pub fn add_uploaded(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        uploader: Option<String>,
    ) {
        self.add_sealed(tx, mark, ts_ms, false, |seal| seal.uploader = uploader);
    }

    /// [`Self::add_file`] for an output of a done compute run.
    pub fn add_output(&mut self, tx: &mut StateTx<'_>, mark: &FileMark, ts_ms: u64) {
        self.add_sealed(tx, mark, ts_ms, true, |seal| seal.output = true);
    }

    /// Holds the sealed file `id` inside the pipeline run that reads or made it, for good.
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
    pub fn add_log(&mut self, tx: &mut StateTx<'_>, mark: &FileMark, ts_ms: u64) {
        self.add_sealed(tx, mark, ts_ms, false, |seal| seal.log = true);
    }

    /// `keep_scope`: the mark's run scope is taken, which only a path that judged it may do.
    fn add_sealed(
        &mut self,
        tx: &mut StateTx<'_>,
        mark: &FileMark,
        ts_ms: u64,
        keep_scope: bool,
        tag: impl FnOnce(&mut FileSeal),
    ) {
        let Some((id, mut record)) = BlobRecord::sealed(mark, ts_ms) else {
            return;
        };
        if !keep_scope {
            record.file.scope = None;
        }
        if let Some(prev) = self.records.get(&id) {
            // A file is named by its content: a file the app holds is this one. Its references
            // and its first uploader stay; an output or log mark adds to it, and an unreferenced
            // file is held again from this mark, so whoever made it has the idle time to keep it.
            let mut kept = prev.clone();
            let seal = &mut kept.file;
            let first = seal.uploader.take();
            tag(seal);
            seal.uploader = first.or(seal.uploader.take());
            // The same bytes marked outside a run's scope (an upload, a final output) are
            // the app's own from now on: a file stays run-scoped only while every mark is.
            if record.file.scope.is_none() {
                seal.scope = None;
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
        tag(&mut record.file);
        let _new = self.idle.insert((ts_ms, id));
        self.put(tx, id, record);
    }

    /// Keeps the unreferenced file `id` from `ts_ms` on, as a new mark of it would: an xcall
    /// queued with it keeps it at least as long as the message may be delivered.
    pub fn keep_from(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32], ts_ms: u64) {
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

    /// Forget a file; the bytes it held against the quota, if the app held it.
    pub fn forget(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32]) -> Option<u64> {
        self.unindex_segments(id);
        let prev = Arc::make_mut(&mut self.records).remove(id)?;
        let _was = self.idle.remove(&(prev.idle_since_ms, *id));
        self.visible_changes = self.visible_changes.wrapping_add(1);
        tx.delete_hidden(rows::CBLOB, id);
        Some(prev.size)
    }

    /// Change the reference counts by `deltas` (from one applied diff). References to a file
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

    /// Forget the files idle for [`BLOB_IDLE_MS`] at `now_ms`, at most [`BLOB_EXPIRY_STEP`];
    /// returns them, with the size each held against the quota.
    pub fn expire(&mut self, tx: &mut StateTx<'_>, now_ms: u64) -> Vec<Expired> {
        let due: Vec<(u64, [u8; 32])> = self
            .idle
            .iter()
            .take_while(|(since, _)| since.saturating_add(BLOB_IDLE_MS) <= now_ms)
            .take(BLOB_EXPIRY_STEP)
            .copied()
            .collect();
        due.into_iter()
            .filter_map(|(_, id)| self.forget(tx, &id).map(|size| (id, size)))
            .collect()
    }

    /// Make the sealed file `id` go with run `scope`: only an upload nothing refers to that is
    /// still the app's own; a file the app also uses, or any run's output, stays the app's.
    /// Whether it moved.
    pub fn rescope(&mut self, tx: &mut StateTx<'_>, id: &[u8; 32], scope: &str) -> bool {
        let Some(mut record) = self.records.get(id).cloned() else {
            return false;
        };
        let f = &mut record.file;
        if record.refs != 0 || f.scope.is_some() || f.log || f.output || f.held || f.final_refs != 0
        {
            return false;
        }
        f.scope = Some(scope.to_owned());
        self.put(tx, *id, record);
        true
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
        self.unindex_segments(&id);
        self.index_segments(&record);
        let _prev = Arc::make_mut(&mut self.records).insert(id, record);
    }
}

/// The key of export log row `seq` in `rows::CBLOB`.
fn export_key(seq: u64) -> Vec<u8> {
    let mut key = EXPORT_KEY.to_vec();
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
}
