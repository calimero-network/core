//! What a job keeps so its receipt can be built after it ends: the content ids of its files, the
//! proof of each run that ended and the attestation of each job node it ran on
//! ([jobs](https://calimero-network.github.io/core/protocol/compute-actions/#job-receipts)).
//!
//! The run records and the delivery queue are deleted as a job proceeds, so the receipt reads only
//! these rows. Each is written by an entry's apply, from that entry and the replica's own state,
//! so every replica keeps the same.

use std::collections::BTreeMap;

use calimero_client::receipt::{Delivered, FileRef, StepRunProof};
use calimero_collections::encoding::key::KeyPart;
use serde::{Deserialize, Serialize};

use super::job_ticks::{run_position, JOB_RUN_MARK, MAX_JOB_RUNS};
use super::jobs::{Job, JobPin, JobState};
use super::runs::RunInputRef;
use super::tables::AppTables;
use super::{parse_hex32, AppMachine};
use crate::attest::AttestationDoc;
use crate::system::rows::{Collection, Rows};

pub const FILE_YAML: u32 = 0; // `jobReceiptFiles` kind of the job's pipeline file
pub const FILE_INPUT: u32 = 1; // kind of an input, by its place in the submit
pub const FILE_DELIVERY: u32 = 2; // kind of a file the runner delivered, by its delivery index

pub const NO_RECEIPT: &str = "NO_RECEIPT"; // the job's rows lack its spec or a file it delivered
pub use calimero_app_host::{MAX_RECEIPT_BYTES, RECEIPT_TOO_LARGE};
pub const JOB_NOT_ENDED: &str = "JOB_NOT_ENDED"; // the job or one of its runs is still going

/// A file a job's receipt names, by content id; `name` is the runner's, for a delivered one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedFile {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub file: FileRef,
}

/// What the receipt of an ended job states, as the node reads it from the rows it kept; the
/// cluster that signs it and the app it belongs to are the signer's to add.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobReceiptSource {
    pub job: Job,
    pub pins: Vec<JobPin>,
    pub yaml: FileRef,
    pub inputs: Vec<FileRef>,
    pub deliveries: Vec<Delivered>,
    /// Each run's proof in start order, without what its job signed unless evidence was asked for.
    pub runs: Vec<StepRunProof>,
    /// The proofs of the runs a resumed job inherited, by job then start order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inherited: Vec<StepRunProof>,
    /// Each job key a proof names, when evidence was asked for.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attestations: BTreeMap<String, AttestationDoc>,
}

/// Why a job has no receipt: the stable code and what it says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unready {
    NoSuchJob,
    NotEnded,
    NoRecord,
    TooLarge,
    Unreadable(String),
}

impl Unready {
    /// The code a refusal carries, for the WIT call and the route alike.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoSuchJob => calimero_app_host::NO_SUCH_JOB,
            Self::NotEnded => JOB_NOT_ENDED,
            Self::NoRecord => NO_RECEIPT,
            Self::TooLarge => RECEIPT_TOO_LARGE,
            Self::Unreadable(_) => "UNREADABLE",
        }
    }
}

/// Removes up to `left` rows of `rows` under `at`, counting them off: whether none is left.
pub(super) fn drop_some<C: Collection>(
    rows: &mut Rows<C>,
    at: &[KeyPart],
    left: &mut usize,
) -> bool {
    if *left == 0 {
        return false;
    }
    let mut keys = Vec::new();
    rows.under_while(at, |key, _| {
        keys.push(key);
        keys.len() < *left
    });
    for key in &keys {
        let _gone = rows.remove(key);
    }
    *left -= keys.len();
    *left > 0
}

/// What a receipt's rows may still add up to as they are read.
struct Budget {
    left: usize,
    over: bool,
}

impl Budget {
    /// Takes `row`'s JSON size; whether the rows so far are still within the cap.
    fn take<T: Serialize>(&mut self, row: &T) -> bool {
        let size = serde_json::to_vec(row).map_or(0, |json| json.len());
        match self.left.checked_sub(size) {
            Some(left) => self.left = left,
            None => self.over = true,
        }
        !self.over
    }
}

/// The receipt source of job `id` from `tables`: only a job that has ended and whose every run
/// has ended has one, so what it states never changes after.
pub fn receipt_source(
    tables: &AppTables,
    id: &str,
    evidence: bool,
) -> Result<JobReceiptSource, Unready> {
    receipt_source_within(tables, id, evidence, MAX_JOB_RUNS, MAX_RECEIPT_BYTES)
}

/// [`receipt_source`] refusing a job that started over `max_runs` runs before it reads a row of
/// them, and a source whose JSON passes `max_bytes`.
pub fn receipt_source_within(
    tables: &AppTables,
    id: &str,
    evidence: bool,
    max_runs: u32,
    max_bytes: usize,
) -> Result<JobReceiptSource, Unready> {
    let job = tables.jobs().get(id).ok_or(Unready::NoSuchJob)?;
    if job.runs > max_runs {
        return Err(Unready::TooLarge);
    }
    let prefix = [KeyPart::Str(id.to_owned())];
    let running = job.state == JobState::Running
        || tables
            .job_runs()
            .any("job", &prefix, |r| r.state.is_active());
    if running {
        return Err(Unready::NotEnded);
    }
    let mut budget = Budget {
        left: max_bytes,
        over: false,
    };
    let (mut yaml, mut inputs, mut deliveries) = (None, Vec::new(), Vec::new());
    tables
        .job_receipt_files()
        .under_while(&prefix, |(_, kind, index), sealed| {
            let fits = budget.take(&sealed);
            match kind {
                FILE_YAML => yaml = Some(sealed.file),
                FILE_INPUT => inputs.push(sealed.file),
                _ => deliveries.push(Delivered {
                    index,
                    name: sealed.name,
                    file: sealed.file,
                }),
            }
            fits
        });
    let mut runs: Vec<StepRunProof> = Vec::new();
    tables
        .job_receipt_proofs()
        .under_while(&prefix, |_, mut p| {
            if !evidence {
                p.job = None;
            }
            let fits = budget.take(&p);
            runs.push(p);
            fits
        });
    let mut attestations = BTreeMap::new();
    if evidence {
        tables
            .job_receipt_keys()
            .under_while(&prefix, |(_, key), doc| {
                let fits = budget.take(&doc);
                let _old = attestations.insert(key, doc);
                fits
            });
    }
    if budget.over {
        return Err(Unready::TooLarge);
    }
    let kept = deliveries.len() == job.delivery_count as usize;
    let yaml = yaml.filter(|_| kept).ok_or(Unready::NoRecord)?;
    let (mut runs, mut inherited): (Vec<_>, Vec<_>) = runs
        .into_iter()
        .partition(|p| run_position(id, &p.run).is_some());
    runs.sort_by_key(|p| run_position(id, &p.run));
    inherited.sort_by_key(|p| inherited_position(&p.run));
    let pins = (tables.job_pins().under(&prefix))
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    tables
        .take_fault()
        .map_or(Ok(()), |e| Err(Unready::Unreadable(e)))?;
    let source = JobReceiptSource {
        job,
        pins,
        yaml,
        inputs,
        deliveries,
        runs,
        inherited,
        attestations,
    };
    match serde_json::to_vec(&source) {
        Ok(json) if json.len() <= max_bytes => Ok(source),
        Ok(_) => Err(Unready::TooLarge),
        Err(e) => Err(Unready::Unreadable(e.to_string())),
    }
}

impl AppMachine {
    /// [`receipt_source`] over this replica's rows.
    pub fn job_receipt_source(
        &self,
        id: &str,
        evidence: bool,
    ) -> Result<JobReceiptSource, Unready> {
        receipt_source(&self.state.component.tables, id, evidence)
    }

    /// The file blob `key` names, by content id, size and plaintext SHA-256.
    fn content_ref(&self, key: &str, size: u64, sha256: &str) -> Option<FileRef> {
        let record = self.state.component.blobs.records.get(&parse_hex32(key)?)?;
        Some(FileRef {
            id: record.file.content_id()?,
            size,
            sha256: sha256.to_owned(),
        })
    }

    /// Keeps the content ids of a submit's files, `yaml` and `inputs` as the app held them; none
    /// when one has no content id, so a job with a yaml row has every input row.
    pub(super) fn seal_inputs(&self, job: &str, yaml: &RunInputRef, inputs: &[RunInputRef]) {
        let named = std::iter::once((FILE_YAML, 0, yaml))
            .chain((0u32..).zip(inputs).map(|(i, f)| (FILE_INPUT, i, f)));
        let sealed: Option<Vec<_>> = named
            .map(|(kind, index, f)| {
                let file = self.content_ref(&f.id, f.size, &f.sha256)?;
                let sealed = SealedFile {
                    name: String::new(),
                    file,
                };
                Some(((job.to_owned(), kind, index), sealed))
            })
            .collect();
        let mut rows = self.state.component.tables.job_receipt_files();
        for (key, sealed) in sealed.into_iter().flatten() {
            let _new = rows.insert(key, sealed);
        }
    }

    /// Drops up to `left` of the rows a job's receipt keeps, counting them off: whether none is
    /// left, so the job's own row may go.
    pub(super) fn drop_receipt_rows(&mut self, job: &str, left: &mut usize) -> bool {
        let tables = &self.state.component.tables;
        let at = [KeyPart::Str(job.to_owned())];
        let mut proofs = tables.job_receipt_proofs();
        let mut keys = tables.job_receipt_keys();
        let mut files = tables.job_receipt_files();
        let mut pins = tables.job_pins();
        drop_some(&mut proofs, &at, left)
            && drop_some(&mut keys, &at, left)
            && drop_some(&mut files, &at, left)
            && drop_some(&mut pins, &at, left)
    }

    /// Keeps delivery `index` of `job`: the name the runner gave `file`, a job file, and its
    /// content id.
    pub(super) fn seal_delivery(&self, job: &str, index: u32, name: &str, file: &RunInputRef) {
        if let Some(file) = self.content_ref(&file.id, file.size, &file.sha256) {
            let sealed = SealedFile {
                name: name.to_owned(),
                file,
            };
            let key = (job.to_owned(), FILE_DELIVERY, index);
            let _new = self
                .state
                .component
                .tables
                .job_receipt_files()
                .insert(key, sealed);
        }
    }
}

/// Where an inherited `run` falls: its job by when it was drawn, then its place in that job's
/// start order.
pub(super) fn inherited_position(run: &str) -> Option<(Drawn, (u32, u32))> {
    let (job, _) = run.split_once(JOB_RUN_MARK)?;
    Some((drawn(job)?, run_position(job, run)?))
}

/// The (term, seq, n) a job id was drawn at: the order jobs, and so a resume chain, were made in.
type Drawn = (u64, u64, u32);

/// The [`Drawn`] of job id `j<term>-<seq>-<n>`.
fn drawn(job: &str) -> Option<Drawn> {
    let mut parts = job.strip_prefix('j')?.split('-');
    let draw = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    Some((draw.0, draw.1, parts.next()?.parse().ok()?))
}
