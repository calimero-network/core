//! What the node keeps of each pipeline step run when it ends, so a receipt can show later which
//! job node ran which assignment and what came out, after the run's own record is gone.

use calimero_client::receipt::{FileRef, JobEvidence, ProofUsage, StepRunProof};

use crate::app::AppMachine;
use crate::attest::AttestationDoc;
use crate::job_wire::report_message;

use super::parse_hex32;
use super::pipelines::{reason_code, run_id, PipelineRun};
use super::runs::{FinalEntry, FinalOutcome, RunRecord};
use super::tables::AppTables;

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
    /// The proof of step run `run`, if it ran and its pipeline run is still kept.
    #[must_use]
    pub fn step_proof(&self, run: &str) -> Option<StepRunProof> {
        self.state.component.tables.step_proofs().get(run)
    }

    /// Keeps the proof of a linked run that ended with `entry`, and the attestation of the job
    /// node it names once per pipeline run; other runs have none.
    pub(super) fn write_step_proof(tables: &AppTables, record: &RunRecord, entry: &FinalEntry) {
        let Some(link) = &record.pipeline else {
            return;
        };
        let attempt = record.attempts.last();
        if let Some(a) = attempt {
            if let Some(doc) = a
                .job_attestation
                .as_ref()
                .filter(|d| d.job_key.as_deref() == Some(a.job_key.as_str()))
            {
                let key = (link.run.clone(), a.job_key.clone());
                let _new = tables.job_attestations().insert(key, doc.clone());
            }
        }
        let proof = StepRunProof {
            run: record.run.clone(),
            step: link.step.clone(),
            index: link.index,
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
        if let Some(r) = &entry.report {
            let evidence = JobEvidence {
                result_sha256: hex::encode(calimero_identity::sha256(&r.result)),
                message: r.message.clone(),
                segments: r.outputs.iter().map(|o| o.segments.clone()).collect(),
                log: r.log.clone(),
            };
            let _new = tables.job_reports().insert(record.run.clone(), evidence);
        }
        let _new = tables.step_proofs().insert(record.run.clone(), proof);
    }

    /// Drops the proofs of every run `pipeline` started, and the job attestations they name,
    /// with its record.
    pub(super) fn drop_step_proofs(tables: &AppTables, pipeline: &PipelineRun) {
        for (name, step) in &pipeline.steps {
            for index in 0..step.started as usize {
                let id = run_id(&pipeline.id, name, index);
                let Some(proof) = tables.step_proofs().remove(&id) else {
                    continue;
                };
                if let Some(key) = proof.job_key {
                    let _gone = tables
                        .job_attestations()
                        .remove(&(pipeline.id.clone(), key));
                }
                let _gone = tables.job_reports().remove(&id);
            }
        }
    }

    /// What step run `run`'s job report signed beyond its proof, if a job reported it.
    #[must_use]
    pub fn job_evidence(&self, run: &str) -> Option<JobEvidence> {
        self.state.component.tables.job_reports().get(run)
    }

    /// The attestation of job key `key` kept for pipeline run `pipeline`.
    #[must_use]
    pub fn job_attestation(&self, pipeline: &str, key: &str) -> Option<AttestationDoc> {
        let key = (pipeline.to_owned(), key.to_owned());
        self.state.component.tables.job_attestations().get(&key)
    }
}
