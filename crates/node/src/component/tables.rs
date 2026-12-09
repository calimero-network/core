//! The node's own records in a component app's group, as `calimero-collections` tables over the
//! group's hidden rows: actions, the xcall outbox and dead letters, compute runs, pipeline runs
//! with their keys, step items, proofs, reports and job attestations, the step cache, and jobs.
//!
//! Spec: [An app group's tables](https://calimero-network.github.io/core/protocol/storage/#an-app-groups-tables)
//!
//! Every row is a hidden row under `app::rows::TABLES` whose hidden key is the collections' tuple
//! key (`(table, "r", key..)`, `(table, "i", index, fields.., key..)`, `(table, "n")`), so the
//! disk shows no id and no order. The store keeps the keys in memory to read a range in order
//! ([`Store::hidden`]); an entry's writes stay in its pending rows until its batch commits, as the
//! system state's do. Each table records its layout's version (`(table, "version")`) with its
//! first write, and a group whose table holds another version than this release reads is refused
//! as it opens ([`VERSIONS`]).

use std::sync::Arc;

use calimero_client::receipt::{JobEvidence, StepRunProof};
use calimero_collections::encoding::key::KeyPart;
use calimero_collections::table::FieldSet;
use calimero_log::{GroupState, StateTx};

use super::action::ActionRecord;
use super::job_receipts::SealedFile;
use super::jobs::{Delivery, Job, JobPin, StepRow};
use super::pipelines::{ItemRow, PipelineRun};
use super::runs::RunRecord;
use super::step_cache::CacheEntry;
use super::xcall::{DeadLetter, Outgoing};
use crate::app::rows;
use crate::attest::AttestationDoc;
use crate::system::rows::{Collection, Rows, Store};
use crate::system::{LogRows, LogTx};

/// A table of one key type and one value type, no index.
macro_rules! table {
    ($(#[$doc:meta])* $ty:ident, $name:literal, $key:ty, $value:ty) => {
        $(#[$doc])*
        pub struct $ty;

        impl Collection for $ty {
            const NAME: &'static str = $name;
            type Key = $key;
            type Value = $value;
        }
    };
}

table!(
    /// The actions started and not ended, by id.
    Actions, "actions", String, ActionRecord
);
table!(
    /// The xcall outbox, by sequence number.
    Outbox, "outbox", u64, Outgoing
);
table!(
    /// The newest dead letters, by their position in the ring.
    DeadLetters, "deadLetters", u64, DeadLetter
);
table!(
    /// Pipeline run records, without their steps' item rows, by pipeline run id.
    Pipelines, "pipelines", String, PipelineRun
);
table!(
    /// The pipeline run a keyed start made, by the key's hash; dropped with the run.
    PipelineKeys, "pipelineKeys", String, String
);
table!(
    /// What a step run made, by `(pipeline run, step, index)`: a step's rows are one key range.
    StepItems, "stepItems", (String, String, u32), ItemRow
);
table!(
    /// The proof of each step run that ran, by step run id.
    StepProofs, "stepProofs", String, StepRunProof
);
table!(
    /// What each step run's job report signs beyond its proof, by step run id.
    JobReports, "jobReports", String, JobEvidence
);
/// Jobs, open or ended, by job id; its `slim` index lists them by when a sweep drops them, the
/// first due, the unslimmed last (an index entry exists for a null part too, ahead of the rest).
pub struct Jobs;

impl Collection for Jobs {
    const NAME: &'static str = "jobs";
    type Key = String;
    type Value = Job;
    const INDEXES: &'static [FieldSet] = &[("slim", &["slimUntilMs"])];

    fn field(value: &Job, field: &str) -> KeyPart {
        match field {
            "slimUntilMs" => KeyPart::Int(match value.slim_until_ms {
                0 => i128::from(u64::MAX),
                at => i128::from(at),
            }),
            _ => KeyPart::None,
        }
    }
}
table!(
    /// How many ended jobs each submitting account keeps their rows and receipt rows of, by
    /// account; a row is gone at zero.
    KeptJobs, "keptJobs", String, u32
);
/// The ended jobs whose rows sweeps are releasing, by job id, with when each was queued or last
/// passed over unfinished; its `queued` index lists them in that order, so a sweep takes the
/// longest waiting first.
pub struct JobReleasing;

impl Collection for JobReleasing {
    const NAME: &'static str = "jobReleasing";
    type Key = String;
    type Value = u64;
    const INDEXES: &'static [FieldSet] = &[("queued", &["queuedMs"])];

    fn field(value: &u64, field: &str) -> KeyPart {
        match field {
            "queuedMs" => KeyPart::Int(i128::from(*value)),
            _ => KeyPart::None,
        }
    }
}
table!(
    /// The packages each job pinned, by `(job, package, version)`.
    JobPins, "jobPins", (String, String, String), JobPin
);
/// The steps of each job's ticks, by `(job, tick, index in start order)`, its `step` index each
/// job's steps of one name, so a selector reads those rows alone.
pub struct JobSteps;

impl Collection for JobSteps {
    const NAME: &'static str = "jobSteps";
    type Key = (String, u32, u32);
    type Value = StepRow;
    const INDEXES: &'static [FieldSet] = &[("step", &["job", "step"])];

    fn field(value: &StepRow, field: &str) -> KeyPart {
        match field {
            "job" => KeyPart::Str(value.job.clone()),
            "step" => KeyPart::Str(value.step.clone()),
            _ => KeyPart::None,
        }
    }
}
/// The files jobs delivered not yet delivered to the app, by `(job, delivery index)`, its
/// `queued` index in the order they were queued.
pub struct JobDeliveries;

impl Collection for JobDeliveries {
    const NAME: &'static str = "jobDeliveries";
    type Key = (String, u32);
    type Value = Delivery;
    const INDEXES: &'static [FieldSet] = &[("queued", &["queuedMs"])];

    fn field(value: &Delivery, field: &str) -> KeyPart {
        match field {
            "queuedMs" => KeyPart::Int(i128::from(value.queued_ms)),
            _ => KeyPart::None,
        }
    }
}
table!(
    /// The proof of each run of a job that ended, by `(job, run id)`: a job's are a range of the key.
    JobReceiptProofs, "jobReceiptProofs", (String, String), StepRunProof
);
table!(
    /// The attestation of each job node a job's runs ran on, by `(job, job key)`.
    JobReceiptKeys, "jobReceiptKeys", (String, String), AttestationDoc
);
table!(
    /// The files a job's receipt names, by `(job, kind, index)`: its pipeline file, inputs and deliveries.
    JobReceiptFiles, "jobReceiptFiles", (String, u32, u32), SealedFile
);
table!(
    /// The attestation of each job node a pipeline run's steps ran on, by `(pipeline run, job key)`.
    JobAttestations, "jobAttestations", (String, String), AttestationDoc
);

/// The files jobs hold, by file id, each naming its job; its `job` index each job's, so an
/// ended job's are released a bounded step at a time.
pub struct JobFiles;

impl Collection for JobFiles {
    const NAME: &'static str = "jobFiles";
    type Key = String;
    type Value = String;
    const INDEXES: &'static [FieldSet] = &[("job", &["job"])];

    fn field(value: &String, field: &str) -> KeyPart {
        match field {
            "job" => KeyPart::Str(value.clone()),
            _ => KeyPart::None,
        }
    }
}

/// The runs jobs started, ticks and steps, by run id, its `active` index listing those not ended
/// and its `job` index each job's, the ended ones first:
/// never in `runs`, so no run set, index or export of the app's names one.
pub struct JobRuns;

impl Collection for JobRuns {
    const NAME: &'static str = "jobRuns";
    type Key = String;
    type Value = RunRecord;
    const INDEXES: &'static [FieldSet] = &[("active", &["active"]), ("job", &["job", "active"])];

    fn field(value: &RunRecord, field: &str) -> KeyPart {
        match field {
            "active" => KeyPart::Bool(value.state.is_active()),
            "job" => KeyPart::Str(value.job.clone().unwrap_or_default()),
            _ => KeyPart::None,
        }
    }
}

/// Compute run records, active or among the last finished, by run id, indexed by the pipeline
/// run and step a run belongs to (none for a run a call started): a pipeline run's runs, or one
/// step's, are a range of the `pipeline` index.
pub struct Runs;

impl Collection for Runs {
    const NAME: &'static str = "runs";
    type Key = String;
    type Value = RunRecord;
    const INDEXES: &'static [FieldSet] = &[("pipeline", &["pipeline", "step"])];

    fn field(value: &RunRecord, field: &str) -> KeyPart {
        let Some(link) = &value.pipeline else {
            return KeyPart::None;
        };
        match field {
            "pipeline" => KeyPart::Str(link.run.clone()),
            "step" => KeyPart::Str(link.step.clone()),
            _ => KeyPart::None,
        }
    }
}

/// The pipeline step cache, by cache key, indexed by age (`seq`, rising with each write or use):
/// the oldest entry is the first of the `age` index.
pub struct StepCache;

impl Collection for StepCache {
    const NAME: &'static str = "stepCache";
    type Key = String;
    type Value = CacheEntry;
    const INDEXES: &'static [FieldSet] = &[("age", &["seq"])];

    fn field(value: &CacheEntry, field: &str) -> KeyPart {
        match field {
            "seq" => KeyPart::Int(i128::from(value.seq)),
            _ => KeyPart::None,
        }
    }
}

/// Every table of an app group with the version of its layout this release reads and writes.
/// A table's layout changes by raising its version here, with a step that brings its rows
/// forward.
pub const VERSIONS: &[(&str, u32)] = &[
    (Actions::NAME, Actions::VERSION),
    (Outbox::NAME, Outbox::VERSION),
    (DeadLetters::NAME, DeadLetters::VERSION),
    (Runs::NAME, Runs::VERSION),
    (Pipelines::NAME, Pipelines::VERSION),
    (PipelineKeys::NAME, PipelineKeys::VERSION),
    (StepItems::NAME, StepItems::VERSION),
    (StepProofs::NAME, StepProofs::VERSION),
    (JobReports::NAME, JobReports::VERSION),
    (JobAttestations::NAME, JobAttestations::VERSION),
    (StepCache::NAME, StepCache::VERSION),
    (Jobs::NAME, Jobs::VERSION),
    (KeptJobs::NAME, KeptJobs::VERSION),
    (JobReleasing::NAME, JobReleasing::VERSION),
    (JobPins::NAME, JobPins::VERSION),
    (JobSteps::NAME, JobSteps::VERSION),
    (JobDeliveries::NAME, JobDeliveries::VERSION),
    (JobReceiptProofs::NAME, JobReceiptProofs::VERSION),
    (JobReceiptKeys::NAME, JobReceiptKeys::VERSION),
    (JobReceiptFiles::NAME, JobReceiptFiles::VERSION),
    (JobRuns::NAME, JobRuns::VERSION),
    (JobFiles::NAME, JobFiles::VERSION),
];

/// An app group's tables over its store. With no group (a state not yet opened) the store holds
/// its rows itself.
///
/// A clone is a copy: it reads the same group, and what one writes the other does not see.
#[derive(Default)]
pub struct AppTables {
    store: Store,
}

impl Clone for AppTables {
    fn clone(&self) -> Self {
        Self {
            store: self.store.copy(),
        }
    }
}

impl std::fmt::Debug for AppTables {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AppTables")
    }
}

impl AppTables {
    /// The tables of `state`'s group, as its rows hold them.
    ///
    /// # Errors
    /// A row that does not read, or a table at another version than [`VERSIONS`] names.
    pub fn open(state: GroupState) -> eyre::Result<Self> {
        Ok(Self {
            store: Store::hidden(Arc::new(LogRows(state)), rows::TABLES, VERSIONS)?,
        })
    }

    /// A copy that reads `state` (the group's rows with those of the entries in flight over
    /// them), for a machine applying ahead of the log.
    #[must_use]
    pub fn fork(&self, state: GroupState) -> Self {
        Self {
            store: self.store.rebase(Arc::new(LogRows(state))),
        }
    }

    /// The store the tables read and write.
    #[must_use]
    pub const fn store(&self) -> &Store {
        &self.store
    }

    pub fn actions(&self) -> Rows<Actions> {
        Rows::over(self.store.clone())
    }

    pub fn outbox(&self) -> Rows<Outbox> {
        Rows::over(self.store.clone())
    }

    pub fn dead_letters(&self) -> Rows<DeadLetters> {
        Rows::over(self.store.clone())
    }

    pub fn runs(&self) -> Rows<Runs> {
        Rows::over(self.store.clone())
    }

    pub fn pipelines(&self) -> Rows<Pipelines> {
        Rows::over(self.store.clone())
    }

    pub fn pipeline_keys(&self) -> Rows<PipelineKeys> {
        Rows::over(self.store.clone())
    }

    pub fn step_items(&self) -> Rows<StepItems> {
        Rows::over(self.store.clone())
    }

    pub fn step_proofs(&self) -> Rows<StepProofs> {
        Rows::over(self.store.clone())
    }

    pub fn job_reports(&self) -> Rows<JobReports> {
        Rows::over(self.store.clone())
    }

    pub fn job_attestations(&self) -> Rows<JobAttestations> {
        Rows::over(self.store.clone())
    }

    pub fn step_cache(&self) -> Rows<StepCache> {
        Rows::over(self.store.clone())
    }

    pub fn jobs(&self) -> Rows<Jobs> {
        Rows::over(self.store.clone())
    }

    pub fn kept_jobs(&self) -> Rows<KeptJobs> {
        Rows::over(self.store.clone())
    }

    pub fn job_releasing(&self) -> Rows<JobReleasing> {
        Rows::over(self.store.clone())
    }

    pub fn job_pins(&self) -> Rows<JobPins> {
        Rows::over(self.store.clone())
    }

    pub fn job_steps(&self) -> Rows<JobSteps> {
        Rows::over(self.store.clone())
    }

    pub fn job_deliveries(&self) -> Rows<JobDeliveries> {
        Rows::over(self.store.clone())
    }

    pub fn job_receipt_proofs(&self) -> Rows<JobReceiptProofs> {
        Rows::over(self.store.clone())
    }

    pub fn job_receipt_keys(&self) -> Rows<JobReceiptKeys> {
        Rows::over(self.store.clone())
    }

    pub fn job_receipt_files(&self) -> Rows<JobReceiptFiles> {
        Rows::over(self.store.clone())
    }

    pub fn job_runs(&self) -> Rows<JobRuns> {
        Rows::over(self.store.clone())
    }

    pub fn job_files(&self) -> Rows<JobFiles> {
        Rows::over(self.store.clone())
    }

    /// Forget a fault a reader outside the log met: it is not the next entry's.
    pub(crate) fn forget_fault(&self) {
        let _before = self.take_fault();
    }

    /// The fault a reader outside the log met, taken: a row it could not read.
    pub(crate) fn take_fault(&self) -> Option<String> {
        self.store.take_fault()
    }

    /// Hand the rows the entry wrote to its batch; a row it could not read or write fails it.
    pub(crate) fn flush(&self, tx: &mut StateTx<'_>) {
        if let Some(fault) = self.store.take_fault() {
            tx.fail(format_args!("an app table: {fault}"));
        }
        self.store.flush(&mut LogTx(tx));
    }

    /// The batch committed: the store lets go of what it held for it.
    pub(crate) fn committed(&self) {
        self.store.committed();
    }
}

/// The hidden key of `table`'s record at `key`, for a test that writes a row under the tables.
#[cfg(test)]
pub fn record_key(table: &str, key: &[KeyPart]) -> Vec<u8> {
    let mut parts = vec![KeyPart::Str(table.into()), KeyPart::Str("r".into())];
    parts.extend_from_slice(key);
    calimero_collections::encoding::key::encode(&parts)
}
