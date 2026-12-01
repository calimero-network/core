//! The files a pipeline run's inputs and intermediate steps make go with the run.
//!
//! A file of a run's scope (`FileSeal::scope`) is kept only on the live nodes: no backup, restore
//! point or recovery file carries its bytes, and the run's scope row (`rows::CRUNSCOPE`, the runs
//! that hold it) is left out of every backup and recovery file ([`crate::backup`]), so after a
//! restore such a file reads as lost. A run holds its own scope and the scope of every input it
//! was handed; the row is deleted when the last run holding it releases its inputs or is dropped,
//! and the files of the scope then read as lost until they are collected. See
//! [Run-scoped files](https://calimero-network.github.io/core/protocol/blobs/#run-scoped-files).

use std::collections::BTreeSet;

use calimero_log::StateTx;
use serde::{Deserialize, Serialize};

use super::pipelines::PipelineRun;
use super::{get_json, parse_hex32, put_json};
use crate::app::{rows, AppMachine};
use crate::component::blobs::FileSeal;

pub(super) const REFERS_TO_SCOPED: &str = "a value refers to a file that goes with its run";

/// A run scope: the runs that hold it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunScopeRow {
    pub holders: BTreeSet<String>,
}

/// What a pipeline run's start brings: the inputs the leader found nothing but pipeline runs
/// refer to, which apply moves into the run's scope ([`super::blobs::BlobTable::rescope`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunScopeGrant {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub inputs: BTreeSet<String>,
}

impl AppMachine {
    /// The scope `id`, as the group holds it.
    #[must_use]
    pub fn run_scope(&self, id: &str) -> Option<RunScopeRow> {
        let raw = self
            .state
            .kv
            .group()?
            .get_hidden(rows::CRUNSCOPE, id.as_bytes())?;
        serde_json::from_slice(&raw).ok()
    }

    /// Whether `seal` goes with a run whose scope is gone (released, or not restored), so no one
    /// may read it any more.
    #[must_use]
    pub fn scope_lost(&self, seal: &FileSeal) -> bool {
        seal.scope
            .as_ref()
            .is_some_and(|scope| self.run_scope(scope).is_none())
    }

    /// The scope a file `rec` makes goes with: its pipeline run's own, for a step the pipeline's
    /// `outputs` do not name; none for a final output, or a run without a scope.
    #[must_use]
    pub fn output_scope(&self, rec: &super::runs::RunRecord) -> Option<String> {
        let link = rec.pipeline.as_ref()?;
        let run = self.pipeline_run(&link.run)?;
        let r = run.retention.as_ref()?;
        (run.final_steps.is_some() && r.run_scopes.contains(&run.id) && !run.is_final(&link.step))
            .then_some(run.id)
    }

    /// Whether an input of `rec` goes with a scope that is gone, so the run can never read it.
    #[must_use]
    pub fn inputs_lost(&self, rec: &super::runs::RunRecord) -> bool {
        self.scopes_of(rec.inputs.iter().map(|i| &i.id))
            .iter()
            .any(|k| self.run_scope(k).is_none())
    }

    /// Whether `diff` stores a reference to a run-scoped file: that file goes with its run, so no
    /// value may point at it.
    pub(super) fn refers_to_scoped(&self, diff: &[crate::app::Write]) -> bool {
        let blobs = &self.state.component.blobs;
        diff.iter()
            .filter_map(|w| w.value.as_ref())
            .flat_map(|v| calimero_app_host::blob_refs(&v.0))
            .any(|id| blobs.is_scoped(&id))
    }

    /// Whether any of the files `files` goes with a run.
    pub(super) fn any_scoped<'a>(&self, files: impl IntoIterator<Item = &'a String>) -> bool {
        !self.scopes_of(files).is_empty()
    }

    /// The run scopes the files `files` go with; none for a file of the app's own.
    fn scopes_of<'a>(&self, files: impl IntoIterator<Item = &'a String>) -> BTreeSet<String> {
        let blobs = &self.state.component.blobs.records;
        files
            .into_iter()
            .filter_map(|id| blobs.get(&parse_hex32(id)?)?.file.as_ref()?.scope.clone())
            .collect()
    }

    /// Store `run`'s own scope, move the pin-only inputs into it and make `run` a holder of the
    /// scope of every input. The scopes held, or why the start is refused.
    pub(super) fn grant_run_scope(
        &mut self,
        tx: &mut StateTx<'_>,
        run: &str,
        grant: &RunScopeGrant,
        files: &BTreeSet<&String>,
    ) -> Result<BTreeSet<String>, &'static str> {
        if get_json::<RunScopeRow>(tx, rows::CRUNSCOPE, run).is_some() {
            return Err(super::pipelines::BAD_START);
        }
        let mut held = self.scopes_of(files.iter().copied());
        if held
            .iter()
            .any(|k| get_json::<RunScopeRow>(tx, rows::CRUNSCOPE, k).is_none())
        {
            return Err(super::pipelines::INPUT_NOT_HELD);
        }
        for id in &grant.inputs {
            if let Some(file) = files.contains(id).then(|| parse_hex32(id)).flatten() {
                let _moved = self.state.component.blobs.rescope(tx, &file, run);
            }
        }
        for key in &held {
            if let Some(mut row) = get_json::<RunScopeRow>(tx, rows::CRUNSCOPE, key) {
                let _new = row.holders.insert(run.to_owned());
                put_json(tx, rows::CRUNSCOPE, key, &row);
            }
        }
        let own = RunScopeRow {
            holders: BTreeSet::from([run.to_owned()]),
        };
        put_json(tx, rows::CRUNSCOPE, run, &own);
        let _own = held.insert(run.to_owned());
        Ok(held)
    }

    /// `run` stops holding its scopes; a scope nothing holds any more is deleted, and its files
    /// read as lost from then on.
    pub(super) fn release_run_scopes(tx: &mut StateTx<'_>, run: &PipelineRun) {
        let Some(r) = run.retention.as_ref() else {
            return;
        };
        for key in &r.run_scopes {
            let Some(mut row) = get_json::<RunScopeRow>(tx, rows::CRUNSCOPE, key) else {
                continue;
            };
            let _held = row.holders.remove(&run.id);
            if row.holders.is_empty() {
                tx.delete_hidden(rows::CRUNSCOPE, key.as_bytes());
            } else {
                put_json(tx, rows::CRUNSCOPE, key, &row);
            }
        }
    }
}
