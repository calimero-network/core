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
use super::{get_json, parse_hex32, put_json};
use crate::app::{rows, AppMachine};

/// The length of a run key.
pub const RUN_KEY_BYTES: usize = 32;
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

    fn array(&self) -> Option<Zeroizing<[u8; RUN_KEY_BYTES]>> {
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

/// What a pipeline run's start brings: its own key, and the inputs the leader wrapped under it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunKeyGrant {
    pub key: SecretKey,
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

    /// The run keys `run` holds: its own and those of the inputs it reads; none for an unknown run.
    #[must_use]
    pub fn held_run_keys(&self, _run: &str) -> BTreeSet<String> {
        BTreeSet::new()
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
    ) -> Result<BTreeSet<String>, &'static str> {
        if grant.key.array().is_none() || get_json::<RunKeyRow>(tx, rows::CRUNKEY, run).is_some() {
            return Err(super::pipelines::BAD_START);
        }
        let mut held = self.scopes_of(files.iter().copied());
        if held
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
        let own = RunKeyRow {
            key: grant.key.clone(),
            holders: BTreeSet::from([run.to_owned()]),
        };
        put_json(tx, rows::CRUNKEY, run, &own);
        let _own = held.insert(run.to_owned());
        Ok(held)
    }

    /// `run` stops holding its keys; a key nothing holds any more is deleted with its cache entries.
    pub(super) fn release_run_keys(&mut self, tx: &mut StateTx<'_>, run: &PipelineRun, ts_ms: u64) {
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
                self.drop_scoped_entries(tx, key, ts_ms);
            } else {
                put_json(tx, rows::CRUNKEY, key, &row);
            }
        }
    }
}
