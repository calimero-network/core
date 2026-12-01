//! The key a pipeline run's inputs and intermediate files are wrapped under.
//!
//! The key is a row of the app's state (`rows::CRUNKEY`), so every replica holds it and a new
//! replica gets it with the snapshot; no backup, recovery file or restore point carries it
//! ([`crate::backup`]). It is drawn by the leader and logged in the run's start, so apply stores
//! the same bytes everywhere. A run holds its own key and the key of every input it was handed;
//! the key is deleted when the last run holding it releases its inputs or is dropped, and every
//! copy of the files wrapped under it is then unreadable. See the
//! [file retention rules](https://calimero-network.github.io/core/protocol/compute-actions/#file-retention).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use calimero_log::{Bytes, StateTx};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use super::pipelines::PipelineRun;
use super::{get_json, host_answer, parse_hex32, put_json, Applied};
use crate::app::{rows, AppMachine};

/// The length of a run key.
pub const RUN_KEY_BYTES: usize = 32;
/// Prepared runs an app holds at once.
pub const MAX_PREPARED_RUNS: usize = 16;
/// Prepared runs one uploader holds at once.
pub const MAX_PREPARED_PER_UPLOADER: usize = 4;
/// Why a start naming a prepared run is refused: it is not this caller's, or it started or expired.
pub const NOT_PREPARED: &str = "the run is not prepared by this caller";
/// How long a prepared run waits for its start: half the hour an upload nothing refers to is held,
/// so a run that expires has its key shredded while its uploads still exist, as lost files.
pub const PREPARED_RUN_TTL_MS: u64 = super::blobs::BLOB_IDLE_MS / 2;
pub const NOT_YOUR_PREPARED_RUN: &str = "no such prepared run is yours";
pub const TOO_MANY_PREPARED: &str = "the app holds as many prepared runs as it may";
pub(super) const REFERS_TO_KEYED: &str = "a value refers to a file that goes with its run";

/// A run key's bytes, wiped when dropped and never printed; on the wire and in the row it is
/// base64, as [`Bytes`] is.
#[derive(Clone)]
pub struct SecretKey(Zeroizing<Vec<u8>>);

impl SecretKey {
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub(crate) fn array(&self) -> Option<Zeroizing<[u8; RUN_KEY_BYTES]>> {
        <[u8; RUN_KEY_BYTES]>::try_from(self.0.as_slice())
            .ok()
            .map(Zeroizing::new)
    }
}

impl PartialEq for SecretKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_slice() == other.0.as_slice()
    }
}

impl Eq for SecretKey {}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey")
    }
}

impl Serialize for SecretKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(self.0.as_slice()))
    }
}

impl<'de> Deserialize<'de> for SecretKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text)
            .map(Self::new)
            .map_err(serde::de::Error::custom)
    }
}

/// A run key and the runs that hold it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunKeyRow {
    pub key: SecretKey,
    pub holders: BTreeSet<String>,
}

/// A run reserved ahead: who may upload into it and start it, and when its key is shredded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepared {
    pub expires_ms: u64,
    /// The name its uploads are recorded under ([`Principal::uploader`](crate::api::Principal)).
    pub uploader: String,
}

/// A run's reservation: its id, the key the leader drew for it and who prepared it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareEntry {
    pub id: String,
    pub key: SecretKey,
    pub uploader: String,
    pub ts_ms: u64,
}

/// The release of a prepared run before its start, by the account that prepared it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardEntry {
    pub id: String,
    pub uploader: String,
    pub ts_ms: u64,
}

/// Whether `id` can be a run's id.
#[must_use]
pub fn valid_run_id(id: &str) -> bool {
    super::pipelines::name_fits(id)
}

/// What a pipeline run's start brings: its own key, and the inputs the leader wrapped under it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunKeyGrant {
    /// The run's key; empty for a prepared run, which already has one.
    pub key: SecretKey,
    /// The start takes a prepared run's key instead of making one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prepared: bool,
    /// The name the starting caller's uploads are recorded under, which a prepared run's start is
    /// held to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    /// File id to the file's data key wrapped under `key`; a file moves only if nothing but
    /// pipeline runs refer to it ([`super::blobs::BlobTable::rescope`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Bytes>,
}

impl AppMachine {
    /// The run key `id`, as the group holds it.
    #[must_use]
    pub fn run_key(&self, id: &str) -> Option<RunKeyRow> {
        let raw = self
            .state
            .kv
            .group()?
            .get_hidden(rows::CRUNKEY, id.as_bytes())?;
        serde_json::from_slice(&raw).ok()
    }

    /// The key `scope` names, as the key its files are wrapped under for `app_id`.
    #[must_use]
    pub fn run_wrap_key(&self, app_id: &str, scope: &str) -> Option<Zeroizing<[u8; 32]>> {
        let key = self.run_key(scope)?.key.array()?;
        Some(Zeroizing::new(crate::files::run_file_key(
            &key, app_id, scope,
        )))
    }

    /// The scope a file `rec` makes is wrapped under: its pipeline run's own key, for a step the
    /// pipeline's `outputs` do not name; none for a final output, or a run without a key.
    #[must_use]
    pub fn output_scope(&self, rec: &super::runs::RunRecord) -> Option<String> {
        let link = rec.pipeline.as_ref()?;
        let run = self.pipeline_run(&link.run)?;
        let r = run.retention.as_ref()?;
        (run.final_steps.is_some() && r.run_keys.contains(&run.id) && !run.is_final(&link.step))
            .then_some(run.id)
    }

    /// Whether an input of `rec` is wrapped under a run key that is gone, so the run can never read it.
    #[must_use]
    pub fn inputs_lost(&self, rec: &super::runs::RunRecord) -> bool {
        self.scopes_of(rec.inputs.iter().map(|i| &i.id))
            .iter()
            .any(|k| self.run_key(k).is_none())
    }

    /// Whether `diff` stores a reference to a file under a run key: that file is shredded with its
    /// run's key, so no value may point at it.
    pub(super) fn refers_to_keyed(&self, diff: &[crate::app::Write]) -> bool {
        let blobs = &self.state.component.blobs;
        diff.iter()
            .filter_map(|w| w.value.as_ref())
            .flat_map(|v| calimero_app_host::blob_refs(&v.0))
            .any(|id| blobs.is_scoped(&id))
    }

    /// Whether any of the sealed files `files` is wrapped under a run key.
    pub(super) fn any_keyed<'a>(&self, files: impl IntoIterator<Item = &'a String>) -> bool {
        !self.scopes_of(files).is_empty()
    }

    /// The run keys the sealed files `files` are wrapped under; none for a file under the app's key.
    fn scopes_of<'a>(&self, files: impl IntoIterator<Item = &'a String>) -> BTreeSet<String> {
        let blobs = &self.state.component.blobs.records;
        files
            .into_iter()
            .filter_map(|id| blobs.get(&parse_hex32(id)?)?.file.as_ref()?.scope.clone())
            .collect()
    }

    /// Store `run`'s own key, move the pin-only inputs under it and make `run` a holder of the key
    /// of every input. The keys held, or why the start is refused.
    pub(super) fn grant_run_key(
        &mut self,
        tx: &mut StateTx<'_>,
        run: &str,
        grant: &RunKeyGrant,
        files: &BTreeSet<&String>,
        now_ms: u64,
    ) -> Result<BTreeSet<String>, &'static str> {
        let reserved = self.state.component.head.prepared.get(run).cloned();
        let has_row = get_json::<RunKeyRow>(tx, rows::CRUNKEY, run).is_some();
        if grant.prepared {
            let mine = reserved.is_some_and(|p| {
                p.expires_ms > now_ms && grant.uploader.as_deref() == Some(p.uploader.as_str())
            });
            if !mine || !has_row {
                return Err(NOT_PREPARED);
            }
        } else if grant.key.array().is_none() || has_row || reserved.is_some() {
            return Err(super::pipelines::BAD_START);
        }
        let mut held = self.scopes_of(files.iter().copied());
        let prepared = &self.state.component.head.prepared;
        if held.iter().any(|k| k != run && prepared.contains_key(k))
            || held
                .iter()
                .any(|k| get_json::<RunKeyRow>(tx, rows::CRUNKEY, k).is_none())
        {
            return Err(super::pipelines::INPUT_NOT_HELD);
        }
        for (id, wrapped) in &grant.inputs {
            if let Some(file) = files.contains(id).then(|| parse_hex32(id)).flatten() {
                let _moved = self.state.component.blobs.rescope(tx, &file, run, wrapped);
            }
        }
        for key in &held {
            if let Some(mut row) = get_json::<RunKeyRow>(tx, rows::CRUNKEY, key) {
                let _new = row.holders.insert(run.to_owned());
                put_json(tx, rows::CRUNKEY, key, &row);
            }
        }
        if grant.prepared {
            let _taken = self.state.component.head.prepared.remove(run);
            if let Some(mut row) = get_json::<RunKeyRow>(tx, rows::CRUNKEY, run) {
                let _new = row.holders.insert(run.to_owned());
                put_json(tx, rows::CRUNKEY, run, &row);
            }
        } else {
            let own = RunKeyRow {
                key: grant.key.clone(),
                holders: BTreeSet::from([run.to_owned()]),
            };
            put_json(tx, rows::CRUNKEY, run, &own);
        }
        let _own = held.insert(run.to_owned());
        Ok(held)
    }

    /// The reservation of the prepared run `id`, if it is still waiting for its start.
    #[must_use]
    pub fn prepared(&self, id: &str) -> Option<Prepared> {
        self.state.component.head.prepared.get(id).cloned()
    }

    /// The reservation of `id` at `now_ms`: still waiting, not past its time, its key there.
    #[must_use]
    pub fn prepared_live(&self, id: &str, now_ms: u64) -> Option<Prepared> {
        self.prepared(id)
            .filter(|p| p.expires_ms > now_ms && self.run_key(id).is_some())
    }

    /// Whether `uploader` may upload into the prepared run `scope` at `now_ms`: it prepared the run.
    #[must_use]
    pub(super) fn may_scope_upload(
        &self,
        scope: &str,
        uploader: Option<&str>,
        now_ms: u64,
    ) -> bool {
        self.prepared_live(scope, now_ms)
            .is_some_and(|p| Some(p.uploader.as_str()) == uploader)
    }

    /// `pipelinePrepare`: reserve the run `entry.id` with the key the leader drew.
    pub(super) fn apply_pipeline_prepare(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        entry: &PrepareEntry,
    ) -> Applied {
        let refuse = |why: &str| host_answer(index, false, why);
        if entry.key.array().is_none()
            || entry.uploader.is_empty()
            || !super::pipelines::name_fits(&entry.id)
        {
            return refuse(super::pipelines::BAD_START);
        }
        let head = &self.state.component.head;
        let by_uploader = head
            .prepared
            .values()
            .filter(|p| p.uploader == entry.uploader)
            .count();
        if head.prepared.len() >= MAX_PREPARED_RUNS || by_uploader >= MAX_PREPARED_PER_UPLOADER {
            return refuse(TOO_MANY_PREPARED);
        }
        if head.prepared.contains_key(&entry.id)
            || get_json::<RunKeyRow>(tx, rows::CRUNKEY, &entry.id).is_some()
            || get_json::<PipelineRun>(tx, rows::CPIPE, &entry.id).is_some()
        {
            return refuse(super::pipelines::KNOWN);
        }
        let row = RunKeyRow {
            key: entry.key.clone(),
            holders: BTreeSet::new(),
        };
        put_json(tx, rows::CRUNKEY, &entry.id, &row);
        let head = &mut self.state.component.head;
        head.last_ts_ms = head.last_ts_ms.max(entry.ts_ms);
        let _new = head.prepared.insert(
            entry.id.clone(),
            Prepared {
                expires_ms: entry.ts_ms.saturating_add(PREPARED_RUN_TTL_MS),
                uploader: entry.uploader.clone(),
            },
        );
        host_answer(index, true, "")
    }

    /// `pipelineDiscard`: release the prepared run `entry.id` before its time.
    pub(super) fn apply_pipeline_discard(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        entry: &DiscardEntry,
    ) -> Applied {
        let head = &mut self.state.component.head;
        head.last_ts_ms = head.last_ts_ms.max(entry.ts_ms);
        let mine = head
            .prepared
            .get(&entry.id)
            .is_some_and(|p| p.uploader == entry.uploader);
        if !mine {
            return host_answer(index, false, NOT_YOUR_PREPARED_RUN);
        }
        let _gone = head.prepared.remove(&entry.id);
        shred_unheld(tx, &entry.id);
        host_answer(index, true, "")
    }

    /// Shreds the key of every prepared run whose time came at `now_ms`.
    /// A reservation whose key is gone (a restore does not carry keys) is dropped too.
    pub(super) fn expire_prepared(&mut self, tx: &mut StateTx<'_>, now_ms: u64) {
        let head = &mut self.state.component.head;
        let due: Vec<String> = head
            .prepared
            .iter()
            .filter(|(id, p)| {
                p.expires_ms <= now_ms || get_json::<RunKeyRow>(tx, rows::CRUNKEY, id).is_none()
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            let _gone = head.prepared.remove(&id);
            shred_unheld(tx, &id);
        }
    }

    /// `run` stops holding its keys; a key nothing holds any more is deleted.
    pub(super) fn release_run_keys(tx: &mut StateTx<'_>, run: &PipelineRun) {
        let Some(r) = run.retention.as_ref() else {
            return;
        };
        for key in &r.run_keys {
            let Some(mut row) = get_json::<RunKeyRow>(tx, rows::CRUNKEY, key) else {
                continue;
            };
            let _held = row.holders.remove(&run.id);
            if row.holders.is_empty() {
                tx.delete_hidden(rows::CRUNKEY, key.as_bytes());
            } else {
                put_json(tx, rows::CRUNKEY, key, &row);
            }
        }
    }
}

/// Deletes the key of a prepared run, unless a run holds it: that one releases it.
fn shred_unheld(tx: &mut StateTx<'_>, id: &str) {
    if get_json::<RunKeyRow>(tx, rows::CRUNKEY, id).is_some_and(|row| row.holders.is_empty()) {
        tx.delete_hidden(rows::CRUNKEY, id.as_bytes());
    }
}
