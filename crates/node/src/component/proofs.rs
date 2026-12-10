//! What the node keeps of each job step run when it ends, so a receipt can show later which
//! job node ran which assignment and what came out, after the run's own record is gone.

use calimero_client::receipt::{
    job_assignment_message, FileRef, JobAssignment, JobEvidence, ProofUsage, StepRunProof,
};

use crate::app::AppMachine;
use crate::job_wire::{caller_bytes, report_message};

use super::parse_hex32;
use super::runs::FailedReason;
use super::runs::{FinalEntry, FinalOutcome, RunRecord};

/// `reason` as its wire name (kebab-case, as serde writes it): stored in proofs, so an exhaustive
/// match, never a fallback that could be empty.
pub(super) fn reason_code(reason: FailedReason) -> String {
    match reason {
        FailedReason::Fuel => "fuel",
        FailedReason::Memory => "memory",
        FailedReason::Trap => "trap",
        FailedReason::AppError => "app-error",
        FailedReason::Integrity => "integrity",
        FailedReason::Cancelled => "cancelled",
        FailedReason::Lost => "lost",
        FailedReason::Refused => "refused",
        FailedReason::Timeout => "timeout",
        FailedReason::Quota => "quota",
        FailedReason::NotGranted => "not-granted",
        FailedReason::TooLarge => "too-large",
    }
    .to_owned()
}

fn outcome_name(outcome: FinalOutcome) -> String {
    match outcome {
        FinalOutcome::Done => "done".to_owned(),
        FinalOutcome::Cancelled => "cancelled".to_owned(),
        FinalOutcome::Failed { reason } => format!("failed:{}", reason_code(reason)),
    }
}

/// SHA-256 of the message the job signed, when the final carries its report.
fn report_hash(record: &RunRecord, entry: &FinalEntry) -> Option<String> {
    let digest = parse_hex32(&record.attempts.last()?.assignment_digest)?;
    let message = report_message(entry.report.as_ref()?, &digest).ok()?;
    Some(hex::encode(calimero_identity::sha256(&message)))
}

impl AppMachine {
    /// Keeps the proof of a job's run that ended with `entry`, and the attestation of the job node
    /// it names once per job; other runs have none.
    pub(super) fn write_step_proof(&self, record: &RunRecord, entry: &FinalEntry) {
        let tables = &self.state.component.tables;
        let Some(job) = &record.job else {
            return;
        };
        let (step, index, reference) = self.job_step_name(job, &record.run);
        let owner = job.clone();
        let attempt = record.attempts.last();
        if let Some(a) = attempt {
            if let Some(doc) = a
                .job_attestation
                .as_ref()
                .filter(|d| d.job_key.as_deref() == Some(a.job_key.as_str()))
            {
                let key = (owner.clone(), a.job_key.clone());
                let _new = tables.job_receipt_keys().insert(key, doc.clone());
            }
        }
        let mut proof = StepRunProof {
            run: record.run.clone(),
            step,
            index,
            outcome: outcome_name(entry.outcome),
            attempt: entry.attempt,
            node: attempt.map(|a| a.node),
            job_key: attempt.map(|a| a.job_key.clone()),
            assignment_digest: attempt.map(|a| a.assignment_digest.clone()),
            report_sha256: report_hash(record, entry),
            signature: entry.report.as_ref().and(entry.signature.clone()),
            outputs: entry
                .outputs
                .iter()
                .map(|o| FileRef {
                    id: o.id.clone(),
                    size: o.size,
                    sha256: hex::encode(&o.sha256.0),
                })
                .collect(),
            usage: ProofUsage {
                cpu_micros: entry.usage.cpu_micros.to_string(),
                gib_micros: entry.usage.gib_micros.to_string(),
                fuel: entry.usage.fuel.to_string(),
            },
            job: None,
        };
        let evidence = entry.report.as_ref().map(|r| JobEvidence {
            result_sha256: hex::encode(calimero_identity::sha256(&r.result)),
            message: r.message.clone(),
            segments: r.outputs.iter().map(|o| o.segments.clone()).collect(),
            log: r.log.clone(),
            assignment: (record.job.is_some())
                .then(|| self.assignment_evidence(record))
                .flatten(),
            reference,
        });
        proof.job = evidence;
        let _new = tables
            .job_receipt_proofs()
            .insert((owner, record.run.clone()), proof);
    }

    /// What the digest of `record`'s last attempt hashes, rebuilt from the run's own record; none
    /// when it does not hash to the digest the attempt recorded.
    fn assignment_evidence(&self, record: &RunRecord) -> Option<JobAssignment> {
        let attempt = record.attempts.last()?;
        let blobs = &self.state.component.blobs.records;
        let inputs = (record.inputs.iter())
            .map(|i| {
                Some(FileRef {
                    id: blobs.get(&parse_hex32(&i.id)?)?.file.content_id()?,
                    size: i.size,
                    sha256: i.sha256.clone(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let assignment = JobAssignment {
            method: record.method.clone(),
            args_sha256: record.args_hash.clone(),
            bundle: record.compute_bundle.clone()?,
            caller: hex::encode(caller_bytes(&record.caller).ok()?),
            owner: record.owner_of(attempt.attempt, ""),
            start_ts_ms: record.start_ts_ms.to_string(),
            fuel: record.caps.fuel.to_string(),
            memory_mib: record.caps.memory_mib,
            wall_secs: record.caps.wall_secs,
            inputs,
        };
        let message =
            job_assignment_message(&self.app_id, &record.run, attempt.attempt, &assignment).ok()?;
        (hex::encode(calimero_identity::sha256(&message)) == attempt.assignment_digest)
            .then_some(assignment)
    }

    /// The runner's name for job `job`'s step run `run`, its place in its tick's starts and what
    /// it was started as: a tick has no name and starts as the job's runner, and its tick number
    /// stands for its place.
    fn job_step_name(&self, job: &str, run: &str) -> (String, u32, String) {
        match super::job_ticks::step_of(job, run) {
            Some((tick, index)) => {
                let row = self.job_steps(job, tick).into_iter().nth(index as usize);
                let (step, method) = row.map(|r| (r.step, r.method)).unwrap_or_default();
                (step, index, method)
            }
            None => {
                let runner = self
                    .state
                    .component
                    .tables
                    .jobs()
                    .get(job)
                    .map(|j| j.runner);
                let tick = super::job_ticks::tick_number(job, run);
                (String::new(), tick, runner.unwrap_or_default())
            }
        }
    }

    /// Whether the attestation of job key `key` is kept for `job`.
    #[must_use]
    pub fn attestation_kept(&self, job: &str, key: &str) -> bool {
        let key = (job.to_owned(), key.to_owned());
        self.state
            .component
            .tables
            .job_receipt_keys()
            .contains_key(&key)
    }
}
