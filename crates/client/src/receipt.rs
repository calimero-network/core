//! The signed receipt of a finished pipeline run: what the node states and the one message it
//! signs, shared by the node that signs it and the client that checks it.

use std::collections::{BTreeMap, HashSet};

use ed25519_dalek::Verifier;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;

use crate::attest::AttestationDoc;

/// What a receipt's signature covers before the receipt.
pub const PIPELINE_RECEIPT_DOMAIN: &[u8] = b"calimero.pipeline.receipt.v1\0";
/// What a job receipt's signature covers before the receipt: its own, so a signature over one kind
/// of receipt is never one over the other.
pub const JOB_RECEIPT_DOMAIN: &[u8] = b"calimero.job.receipt.v1\0";
/// A receipt without job evidence (what a caller gets unless it asks for more).
pub const RECEIPT_VERSION_SIGNED: u32 = 1;
/// A receipt whose proofs carry what each job signed and whose job keys carry their attestations.
pub const RECEIPT_VERSION_JOBS: u32 = 2;
/// The `modules` name of the app's own compute component.
pub const SELF_MODULE: &str = "self";
/// What a job node's report signature covers before the report.
pub const JOB_REPORT_DOMAIN: &[u8] = b"calimero.compute.report.v1\0";
/// Tags the module log a report carries, after everything else it signs.
pub const JOB_REPORT_LOG_DOMAIN: &[u8] = b"calimero.compute.report.log.v1\0";

/// What the assignment digest a job's report binds is the SHA-256 of, before the assignment.
pub const JOB_ASSIGNMENT_DOMAIN: &[u8] = b"calimero.compute.assignment.digest.v1\0";
/// The reasons a job's own report gives for a failed run.
pub const JOB_FAIL_REASONS: &[&str] = &[
    "fuel",
    "memory",
    "trap",
    "app-error",
    "integrity",
    "cancelled",
];
/// The reasons only the leader gives, with no report; any other reason is refused.
pub const LEADER_FAIL_REASONS: &[&str] = &[
    "lost",
    "refused",
    "timeout",
    "quota",
    "not-granted",
    "too-large",
];

/// The leader's reasons whose proof may carry the job's signed report of the same reason: an
/// attempt that ran to its wall cap ends the run `timeout`, its job node having signed so.
pub const SIGNED_LEADER_REASONS: &[&str] = &["timeout"];

/// A file named by id, size and plaintext SHA-256 (hex).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileRef {
    pub id: String,
    pub size: u64,
    pub sha256: String,
}

/// What a step run used, as decimal strings (a JSON number loses precision past 2^53).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProofUsage {
    pub cpu_micros: String,
    pub gib_micros: String,
    pub fuel: String,
}

/// What the node kept of one step run when it ended: which job node ran which assignment and
/// what came out. The report fields are absent for a run the leader ended without a report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StepRunProof {
    pub run: String,
    pub step: String,
    pub index: u32,
    /// How the run ended: `done`, `cancelled` or `failed:<reason>`.
    pub outcome: String,
    /// The attempt that ended it; zero when none was ever assigned.
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_digest: Option<String>,
    /// SHA-256 of the job's signed report message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_sha256: Option<String>,
    /// The job key's signature over that message, hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    pub outputs: Vec<FileRef>,
    pub usage: ProofUsage,
    /// What the job's report signs that the fields above do not (version 2 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobEvidence>,
}

/// A file a job run wrote as its report signs it: the file id, plaintext size and SHA-256, and
/// the SHA-256 of each segment of its ciphertext, all lowercase hex.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobOutput {
    pub id: String,
    pub size: u64,
    pub sha256: String,
    pub segments: Vec<String>,
}

/// What a job run's assignment digest hashes besides the app, run and attempt its proof names:
/// every field of the assignment but the run token and the wrapped noise seed, which stay with
/// the cluster, and the argument bytes and each input's segment list, which the digest takes by
/// hash (an input's id is the hash of its segment list).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobAssignment {
    pub method: String,
    /// SHA-256 of the method's argument bytes, hex.
    pub args_sha256: String,
    /// The compute component's hash, hex.
    pub bundle: String,
    /// The caller as the assignment encodes it (a tag byte, then length-prefixed fields), hex.
    pub caller: String,
    /// The app's owner the assignment names.
    pub owner: String,
    /// The run's fixed clock, a decimal.
    pub start_ts_ms: String,
    /// The run's fuel budget, a decimal.
    pub fuel: String,
    pub memory_mib: u32,
    pub wall_secs: u32,
    /// The files the run read, in the order the assignment lists them.
    pub inputs: Vec<FileRef>,
}

/// The rest of what a job's report signs, so a verifier rebuilds the exact message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobEvidence {
    /// SHA-256 of the method's return bytes, hex.
    pub result_sha256: String,
    /// The failure text of an app-error or trap report.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// The segment hashes of each output, in the order of the proof's `outputs`.
    pub segments: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<JobOutput>,
    /// What the proof's assignment digest hashes (a job receipt's runs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<JobAssignment>,
    /// What the run was started as: `<method>`, or `<package>@<version>:<method>` (a job receipt's
    /// runs only).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reference: String,
}

/// A run answered from the step cache: it ran nothing, so it has no proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CachedRun {
    pub index: u32,
    pub cached: bool,
    pub cache_key: String,
}

/// One run of a step in a receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RunEntry {
    Cached(CachedRun),
    Ran(Box<StepRunProof>),
}

/// One step of the run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StepReceipt {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub runs: Vec<RunEntry>,
}

/// What the node states about a finished pipeline run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PipelineReceipt {
    pub version: u32,
    /// The cluster identity key, hex.
    pub cluster: String,
    pub app: String,
    pub run: String,
    pub pipeline: String,
    /// The package release the run started under.
    pub release: String,
    pub pipeline_hash: String,
    /// Step to the compute component hash it ran, `self` included.
    pub modules: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, Vec<FileRef>>,
    pub params: BTreeMap<String, Value>,
    pub state: String,
    pub start_ts_ms: u64,
    pub end_ts_ms: u64,
    pub steps: BTreeMap<String, StepReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_so_far: Option<String>,
    /// Each job key a proof names, its job node's `purpose=jobs` attestation as the leader
    /// verified it before assigning the run (version 2 only).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub job_attestations: BTreeMap<String, AttestationDoc>,
}

/// A file a job's runner delivered to its app: the delivery's index, the name the runner gave it
/// and the file's content id, size and plaintext SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delivered {
    pub index: u32,
    pub name: String,
    pub file: FileRef,
}

/// What a job used in all, as decimal strings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobUsage {
    pub fuel: String,
    pub wall_ms: String,
}

/// What the node states about an ended job. `runs` lists every run the job started that ran or
/// was assigned, its ticks and steps, in start order; a step the budget refused starts no run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobReceipt {
    /// [`RECEIPT_VERSION_SIGNED`] or, with what each job signed, [`RECEIPT_VERSION_JOBS`].
    pub version: u32,
    /// The cluster identity key, hex.
    pub cluster: String,
    pub app: String,
    pub job: String,
    /// The package release the app ran when the job was submitted.
    pub release: String,
    /// The runner as the submitter named it: `<method>`, or `<package>@<version>:<method>`.
    pub runner: String,
    /// How it ended: `finished`, `failed` or `cancelled`.
    pub state: String,
    /// The node's code or the runner's own reason for a job that did not finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub created_ts_ms: u64,
    /// The submitter as a run's assignment encodes its caller, hex (version 2 only).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub submitter: String,
    /// The app's owner when the job was submitted, which every run's assignment names (version 2 only).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    pub yaml: FileRef,
    pub inputs: Vec<FileRef>,
    /// The compute component hash each module ran: `self` for the app's own, else `package@version`.
    pub modules: BTreeMap<String, String>,
    pub deliveries: Vec<Delivered>,
    pub runs: Vec<StepRunProof>,
    pub usage: JobUsage,
    /// Each job key a proof names, its job node's `purpose=jobs` attestation as the leader
    /// verified it before assigning the run (version 2 only).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub job_attestations: BTreeMap<String, AttestationDoc>,
}

/// `GET /apps/{app}/pipeline-runs/{run}/receipt`: the receipt as the node built it (kept as JSON
/// so the bytes signed are the ones sent), the answering node and its receipt key's signature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceiptAnswer {
    pub receipt: Value,
    pub node: u64,
    /// Ed25519 over [`receipt_message`], hex.
    pub signature: String,
}

/// The bytes signed: [`PIPELINE_RECEIPT_DOMAIN`] then the receipt's canonical JSON (RFC 8785).
#[must_use]
pub fn receipt_message(receipt: &Value) -> Vec<u8> {
    signed_message(PIPELINE_RECEIPT_DOMAIN, receipt)
}

/// The bytes a job receipt's signature covers: [`JOB_RECEIPT_DOMAIN`] then its canonical JSON.
#[must_use]
pub fn job_receipt_message(receipt: &Value) -> Vec<u8> {
    signed_message(JOB_RECEIPT_DOMAIN, receipt)
}

fn signed_message(domain: &[u8], receipt: &Value) -> Vec<u8> {
    let mut m = domain.to_vec();
    m.extend(serde_json_canonicalizer::to_vec(receipt).unwrap_or_default());
    m
}

/// Checks `answer` is signed by `key` (the answering node's attested receipt key) and returns the
/// receipt it carries.
pub fn verify_pipeline_receipt(
    answer: &ReceiptAnswer,
    key: &[u8; 32],
) -> eyre::Result<PipelineReceipt> {
    verified(answer, key, &receipt_message(&answer.receipt))
}

/// What a caller holds a job receipt to besides its signature: the receipt is of this app and
/// job, and of at least this version.
#[derive(Clone, Copy, Debug)]
pub struct JobExpect<'a> {
    pub app: &'a str,
    pub job: &'a str,
    pub min_version: u32,
}

/// [`verify_pipeline_receipt`] for a job receipt, under [`JOB_RECEIPT_DOMAIN`]: a known version
/// (1 or 2), at least `expect.min_version`, of `expect.app` and `expect.job`.
pub fn verify_signed_job_receipt(
    answer: &ReceiptAnswer,
    key: &[u8; 32],
    expect: &JobExpect<'_>,
) -> eyre::Result<JobReceipt> {
    let receipt: JobReceipt = verified(answer, key, &job_receipt_message(&answer.receipt))?;
    if ![RECEIPT_VERSION_SIGNED, RECEIPT_VERSION_JOBS].contains(&receipt.version) {
        eyre::bail!("version {} is not a job receipt version", receipt.version);
    }
    if receipt.version < expect.min_version {
        eyre::bail!(
            "the receipt is version {}, below the {} expected",
            receipt.version,
            expect.min_version
        );
    }
    if receipt.app != expect.app || receipt.job != expect.job {
        eyre::bail!(
            "the receipt is of job {} of app {}, not job {} of app {}",
            receipt.job,
            receipt.app,
            expect.job,
            expect.app
        );
    }
    Ok(receipt)
}

fn verified<T: serde::de::DeserializeOwned>(
    answer: &ReceiptAnswer,
    key: &[u8; 32],
    message: &[u8],
) -> eyre::Result<T> {
    let vk = ed25519_dalek::VerifyingKey::from_bytes(key)
        .map_err(|e| eyre::eyre!("not a receipt key: {e}"))?;
    let sig = hex::decode(&answer.signature)
        .ok()
        .and_then(|b| <[u8; 64]>::try_from(b).ok())
        .ok_or_else(|| eyre::eyre!("the signature is not 64 bytes of hex"))?;
    vk.verify(message, &ed25519_dalek::Signature::from_bytes(&sig))
        .map_err(|_| eyre::eyre!("the receipt is not signed by that key"))?;
    // The receipt as signed: JCS writes every number as an f64, so two spellings of one past 2^53
    // verify alike, and only the canonical one is what the node signed.
    let canonical = serde_json_canonicalizer::to_vec(&answer.receipt)?;
    Ok(serde_json::from_slice(&canonical)?)
}

/// One job report's signed fields, in the order [`report_message`] writes them.
pub struct ReportFields<'a> {
    /// SHA-256 of the assignment message the job ran.
    pub assignment: &'a [u8; 32],
    pub app: &'a str,
    pub run: &'a str,
    pub attempt: u32,
    /// `None` for a done report, else the reason it failed (one of [`JOB_FAIL_REASONS`]).
    pub reason: Option<&'a str>,
    pub message: &'a str,
    pub result_sha256: &'a [u8; 32],
    pub outputs: &'a [JobOutput],
    /// CPU micros, GiB micros, fuel.
    pub usage: [u64; 3],
    pub log: Option<&'a JobOutput>,
}

fn push_prefixed(m: &mut Vec<u8>, field: &[u8]) -> eyre::Result<()> {
    let len = u32::try_from(field.len()).map_err(|_| eyre::eyre!("a field is too long"))?;
    m.extend_from_slice(&len.to_be_bytes());
    m.extend_from_slice(field);
    Ok(())
}

/// The 32 bytes of a hash spelled as the wire spells it: 64 lowercase hex digits.
pub fn hash_bytes(text: &str) -> eyre::Result<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        eyre::bail!("a hash is 64 lowercase hex digits");
    }
    let mut out = [0; 32];
    hex::decode_to_slice(text, &mut out)?;
    Ok(out)
}

fn push_output(m: &mut Vec<u8>, output: &JobOutput) -> eyre::Result<()> {
    m.extend_from_slice(&hash_bytes(&output.id)?);
    m.extend_from_slice(&output.size.to_be_bytes());
    m.extend_from_slice(&hash_bytes(&output.sha256)?);
    let count =
        u32::try_from(output.segments.len()).map_err(|_| eyre::eyre!("too many segments"))?;
    m.extend_from_slice(&count.to_be_bytes());
    for segment in &output.segments {
        m.extend_from_slice(&hash_bytes(segment)?);
    }
    Ok(())
}

/// The bytes whose SHA-256 is a job run's assignment digest: [`JOB_ASSIGNMENT_DOMAIN`], the
/// length-prefixed app and run, the attempt, the length-prefixed method, the hashes as their 32
/// bytes, the length-prefixed caller bytes and owner, the clock and budget big-endian, then the
/// inputs (id, size, SHA-256) behind their count.
pub fn job_assignment_message(
    app: &str,
    run: &str,
    attempt: u32,
    a: &JobAssignment,
) -> eyre::Result<Vec<u8>> {
    let mut m = JOB_ASSIGNMENT_DOMAIN.to_vec();
    push_prefixed(&mut m, app.as_bytes())?;
    push_prefixed(&mut m, run.as_bytes())?;
    m.extend_from_slice(&attempt.to_be_bytes());
    push_prefixed(&mut m, a.method.as_bytes())?;
    m.extend_from_slice(&hash_bytes(&a.args_sha256)?);
    m.extend_from_slice(&hash_bytes(&a.bundle)?);
    let caller = hex::decode(&a.caller)
        .ok()
        .filter(|bytes| hex::encode(bytes) == a.caller)
        .ok_or_else(|| eyre::eyre!("the caller is not lowercase hex"))?;
    push_prefixed(&mut m, &caller)?;
    push_prefixed(&mut m, a.owner.as_bytes())?;
    m.extend_from_slice(&decimal(&a.start_ts_ms)?.to_be_bytes());
    m.extend_from_slice(&decimal(&a.fuel)?.to_be_bytes());
    m.extend_from_slice(&a.memory_mib.to_be_bytes());
    m.extend_from_slice(&a.wall_secs.to_be_bytes());
    let count = u32::try_from(a.inputs.len()).map_err(|_| eyre::eyre!("too many inputs"))?;
    m.extend_from_slice(&count.to_be_bytes());
    for input in &a.inputs {
        m.extend_from_slice(&hash_bytes(&input.id)?);
        m.extend_from_slice(&input.size.to_be_bytes());
        m.extend_from_slice(&hash_bytes(&input.sha256)?);
    }
    Ok(m)
}

/// The bytes a job node signs for one report: [`JOB_REPORT_DOMAIN`], the assignment digest, the
/// length-prefixed app, run, reason and message, the result's hash, the outputs, the usage, then
/// the log after [`JOB_REPORT_LOG_DOMAIN`]; integers big-endian, hashes as their 32 bytes.
pub fn report_message(f: &ReportFields<'_>) -> eyre::Result<Vec<u8>> {
    let mut m = JOB_REPORT_DOMAIN.to_vec();
    m.extend_from_slice(f.assignment);
    push_prefixed(&mut m, f.app.as_bytes())?;
    push_prefixed(&mut m, f.run.as_bytes())?;
    m.extend_from_slice(&f.attempt.to_be_bytes());
    m.push(u8::from(f.reason.is_some()));
    push_prefixed(&mut m, f.reason.unwrap_or_default().as_bytes())?;
    push_prefixed(&mut m, f.message.as_bytes())?;
    m.extend_from_slice(f.result_sha256);
    let count = u32::try_from(f.outputs.len()).map_err(|_| eyre::eyre!("too many outputs"))?;
    m.extend_from_slice(&count.to_be_bytes());
    for output in f.outputs {
        push_output(&mut m, output)?;
    }
    for n in f.usage {
        m.extend_from_slice(&n.to_be_bytes());
    }
    if let Some(log) = f.log {
        m.extend_from_slice(JOB_REPORT_LOG_DOMAIN);
        push_output(&mut m, log)?;
    }
    Ok(m)
}

/// The reason a job signed for a proof's `outcome`: `Some(None)` for done, `Some(Some(r))` for a
/// job's failure, `None` for an end only the leader gives (a cancel is the job's when it reported,
/// and so is a `timeout`: its job node signed that it ran to its wall cap).
fn signed_reason(outcome: &str, reported: bool) -> eyre::Result<Option<Option<&str>>> {
    if outcome == "done" {
        return Ok(Some(None));
    }
    if outcome == "cancelled" {
        return Ok(reported.then_some(Some("cancelled")));
    }
    let reason = outcome
        .strip_prefix("failed:")
        .ok_or_else(|| eyre::eyre!("the outcome {outcome:?} is not one a run ends with"))?;
    if JOB_FAIL_REASONS.contains(&reason) {
        return Ok(Some(Some(reason)));
    }
    if !LEADER_FAIL_REASONS.contains(&reason) {
        eyre::bail!("the outcome {outcome:?} is not one a run ends with");
    }
    Ok((reported && SIGNED_LEADER_REASONS.contains(&reason)).then_some(Some(reason)))
}

/// A decimal `u64` as the receipt spells usage: its digits without a leading zero.
fn decimal(text: &str) -> eyre::Result<u64> {
    let n: u64 = text
        .parse()
        .ok()
        .filter(|n: &u64| n.to_string() == text)
        .ok_or_else(|| eyre::eyre!("{text:?} is not a decimal integer"))?;
    Ok(n)
}

/// Checks one step run's proof: it is the run the receipt's pipeline run, step and index name,
/// and either the leader ended it (no report, no outputs, no usage) or its job node signed a
/// report that says exactly what the proof says (a wall-capped `failed:timeout` may carry its
/// job's signed `timeout` report, [`SIGNED_LEADER_REASONS`]). Answers the job key and node of a
/// signed one.
fn check_proof(
    receipt: &PipelineReceipt,
    step: &str,
    p: &StepRunProof,
) -> eyre::Result<Option<(String, u64)>> {
    let expected = format!("{}.{step}.{}", receipt.run, p.index);
    if p.run != expected || p.step != step {
        eyre::bail!("the proof of {} is listed as {expected}", p.run);
    }
    check_report(&receipt.app, p)
}

/// What [`check_proof`] says of a proof once it is known to be the run's own: the checks on what
/// the leader or the job signed, with `app` the report names.
fn check_report(app: &str, p: &StepRunProof) -> eyre::Result<Option<(String, u64)>> {
    let reported = p.signature.is_some();
    let Some(reason) = signed_reason(&p.outcome, reported)? else {
        let zero = [&p.usage.cpu_micros, &p.usage.gib_micros, &p.usage.fuel]
            .iter()
            .all(|n| n.as_str() == "0");
        if reported
            || p.report_sha256.is_some()
            || p.job.is_some()
            || !p.outputs.is_empty()
            || !zero
        {
            eyre::bail!(
                "{} ended {} by the leader, yet names a report, outputs or usage",
                p.run,
                p.outcome
            );
        }
        return Ok(None);
    };
    let missing =
        |what: &str| eyre::eyre!("{} ended {} but its proof has no {what}", p.run, p.outcome);
    let node = p.node.ok_or_else(|| missing("job node"))?;
    let key = p.job_key.as_deref().ok_or_else(|| missing("job key"))?;
    let digest = p
        .assignment_digest
        .as_deref()
        .ok_or_else(|| missing("assignment digest"))?;
    let report_sha256 = p
        .report_sha256
        .as_deref()
        .ok_or_else(|| missing("report hash"))?;
    let signature = p
        .signature
        .as_deref()
        .ok_or_else(|| missing("report signature"))?;
    let job = p
        .job
        .as_ref()
        .ok_or_else(|| missing("job evidence (it ended before receipts carried it)"))?;
    if job.segments.len() != p.outputs.len() {
        eyre::bail!(
            "{}: the job evidence lists segments for {} outputs, the proof {}",
            p.run,
            job.segments.len(),
            p.outputs.len()
        );
    }
    let outputs: Vec<JobOutput> = p
        .outputs
        .iter()
        .zip(&job.segments)
        .map(|(o, segments)| JobOutput {
            id: o.id.clone(),
            size: o.size,
            sha256: o.sha256.clone(),
            segments: segments.clone(),
        })
        .collect();
    let message = report_message(&ReportFields {
        assignment: &hash_bytes(digest)?,
        app,
        run: &p.run,
        attempt: p.attempt,
        reason,
        message: &job.message,
        result_sha256: &hash_bytes(&job.result_sha256)?,
        outputs: &outputs,
        usage: [
            decimal(&p.usage.cpu_micros)?,
            decimal(&p.usage.gib_micros)?,
            decimal(&p.usage.fuel)?,
        ],
        log: job.log.as_ref(),
    })
    .map_err(|e| eyre::eyre!("{}: {e}", p.run))?;
    if hex::encode(sha2::Sha256::digest(&message)) != report_sha256 {
        eyre::bail!(
            "{}: the report hash is not that of what the proof says",
            p.run
        );
    }
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&hash_bytes(key)?)
        .map_err(|e| eyre::eyre!("{}: not a job key: {e}", p.run))?;
    let sig = hex::decode(signature)
        .ok()
        .and_then(|b| <[u8; 64]>::try_from(b).ok())
        .ok_or_else(|| eyre::eyre!("{}: the report signature is not 64 bytes of hex", p.run))?;
    vk.verify_strict(&message, &ed25519_dalek::Signature::from_bytes(&sig))
        .map_err(|_| eyre::eyre!("{}: the job key did not sign what the proof says", p.run))?;
    Ok(Some((key.to_owned(), node)))
}

/// The attestation `receipt` carries for job key `key` on node `node`, if it names that key, that
/// node of `cluster` (the name every replica's quote bound) and the receipt's cluster identity.
/// Whether its quote binds them is [`crate::attest::verify_job_key`]'s to check.
pub fn job_attestation<'a>(
    receipt: &'a PipelineReceipt,
    cluster: &str,
    key: &str,
    node: u64,
) -> eyre::Result<&'a AttestationDoc> {
    attestation_of(
        &receipt.job_attestations,
        &receipt.cluster,
        cluster,
        key,
        node,
    )
}

fn attestation_of<'a>(
    docs: &'a BTreeMap<String, AttestationDoc>,
    identity: &str,
    cluster: &str,
    key: &str,
    node: u64,
) -> eyre::Result<&'a AttestationDoc> {
    let doc = docs
        .get(key)
        .ok_or_else(|| eyre::eyre!("the receipt carries no attestation for it"))?;
    if doc.job_key.as_deref() != Some(key) {
        eyre::bail!("its attestation is another key's");
    }
    if doc.node != node || doc.cluster != cluster {
        eyre::bail!(
            "it is attested as node {} of cluster {}, not node {node} of {cluster}",
            doc.node,
            doc.cluster
        );
    }
    if doc.cluster_identity.as_deref() != Some(identity) {
        eyre::bail!("its job node takes work from another cluster identity");
    }
    Ok(doc)
}

/// Checks every step run's proof of a version 2 receipt (`check_proof`), each step's runs listed
/// once in index order, and answers each job key that signed a report with the node it ran on; a
/// key named on two nodes is refused. Whose key each is, its attestation in `job_attestations`, is
/// for the caller to verify. What a job signed is proven; the rest (step and run states, cached
/// runs, and the node and key a leader-ended run names) is the signing replica's word.
pub fn verify_job_reports(receipt: &PipelineReceipt) -> eyre::Result<BTreeMap<String, u64>> {
    if receipt.version != RECEIPT_VERSION_JOBS {
        eyre::bail!(
            "the receipt is version {}; only version {RECEIPT_VERSION_JOBS} carries what each job signed",
            receipt.version
        );
    }
    let mut keys = BTreeMap::new();
    for (step, s) in &receipt.steps {
        for (i, entry) in s.runs.iter().enumerate() {
            let index = match entry {
                RunEntry::Ran(p) => p.index,
                RunEntry::Cached(c) => c.index,
            };
            if usize::try_from(index).ok() != Some(i) {
                eyre::bail!("step {step} lists run {index} where run {i} belongs");
            }
            let p = match entry {
                RunEntry::Cached(c) if c.cached => continue,
                RunEntry::Cached(_) => eyre::bail!("step {step} run {i} is listed as not cached"),
                RunEntry::Ran(p) => p,
            };
            if let Some((key, node)) = check_proof(receipt, step, p)? {
                if *keys.entry(key.clone()).or_insert(node) != node {
                    eyre::bail!("job key {key} is named on two nodes");
                }
            }
        }
    }
    Ok(keys)
}

/// Checks every run of a version 2 job receipt: each is one of the job's own runs, listed once in
/// start order, and carries what its job node signed (`check_report`). Answers each job key that
/// signed a report with its node; a key named on two nodes is refused. The attestation of each
/// key, in `job_attestations`, is for the caller to verify ([`job_run_attestation`]). What a job
/// signed is proven; the rest (a leader-ended run's node and key, the delivered files, the usage
/// in all and the end state) is the signing replica's word.
pub fn verify_job_runs(receipt: &JobReceipt) -> eyre::Result<BTreeMap<String, u64>> {
    if receipt.version != RECEIPT_VERSION_JOBS {
        eyre::bail!(
            "the receipt is version {}; only version {RECEIPT_VERSION_JOBS} carries what each job signed",
            receipt.version
        );
    }
    let mut keys = BTreeMap::new();
    let mut last = None;
    let mut known: HashSet<&FileRef> = std::iter::once(&receipt.yaml)
        .chain(&receipt.inputs)
        .collect();
    for p in &receipt.runs {
        let at = job_run_position(&receipt.job, &p.run)
            .ok_or_else(|| eyre::eyre!("{} is no run of job {}", p.run, receipt.job))?;
        // A tick has no step and its tick number for index; a step's index is its own.
        let (index, tick) = if at.1 == 0 {
            (at.0, true)
        } else {
            (at.1 - 1, false)
        };
        if p.index != index || (tick && !p.step.is_empty()) {
            eyre::bail!("the proof of {} names the wrong step or index", p.run);
        }
        if last.is_some_and(|l| l >= at) {
            eyre::bail!("{} is listed out of start order or twice", p.run);
        }
        last = Some(at);
        if let Some((key, node)) = check_report(&receipt.app, p)? {
            check_assignment(receipt, &known, p)?;
            if *keys.entry(key.clone()).or_insert(node) != node {
                eyre::bail!("job key {key} is named on two nodes");
            }
        }
        known.extend(&p.outputs);
    }
    if receipt.modules.contains_key("") {
        eyre::bail!("the receipt pins a module named empty");
    }
    Ok(keys)
}

/// What a run's job-signed report binds, held to the job: its assignment preimage hashes to the
/// digest the report names, runs a module the receipt pins and reads only files the receipt
/// names as an input, the yaml or an output of an earlier run. `known` holds those files.
fn check_assignment(
    receipt: &JobReceipt,
    known: &HashSet<&FileRef>,
    p: &StepRunProof,
) -> eyre::Result<()> {
    let a = p
        .job
        .as_ref()
        .and_then(|j| j.assignment.as_ref())
        .ok_or_else(|| eyre::eyre!("{} has no assignment evidence", p.run))?;
    let message = job_assignment_message(&receipt.app, &p.run, p.attempt, a)
        .map_err(|e| eyre::eyre!("{}: {e}", p.run))?;
    if p.assignment_digest.as_deref() != Some(&hex::encode(sha2::Sha256::digest(&message))) {
        eyre::bail!(
            "{}: the assignment evidence does not hash to the digest the job signed",
            p.run
        );
    }
    let reference = p.job.as_ref().map_or("", |j| j.reference.as_str());
    let (module, method) = match reference.split_once(':') {
        Some((release, method)) if release.contains('@') => (release, method),
        Some(_) => ("", ""),
        None => (SELF_MODULE, reference),
    };
    if method.is_empty() || method != a.method || receipt.modules.get(module) != Some(&a.bundle) {
        eyre::bail!(
            "{} did not run the method and module it was started as",
            p.run
        );
    }
    if a.caller != receipt.submitter || a.owner != receipt.owner {
        eyre::bail!("{} ran for a caller or owner the job does not name", p.run);
    }
    if let Some(input) = a.inputs.iter().find(|i| !known.contains(i)) {
        eyre::bail!(
            "{} read file {}, which is no input of the job nor output of an earlier run",
            p.run,
            input.id
        );
    }
    Ok(())
}

/// Where `run` falls in job `job`'s start order, `(tick, 0)` for the tick `<job>:t<tick>` and
/// `(tick, index + 1)` for its step `<job>:s<tick>.<index>`; none for any other spelling.
fn job_run_position(job: &str, run: &str) -> Option<(u32, u32)> {
    let rest = run.strip_prefix(job)?.strip_prefix(':')?;
    let position = match rest.strip_prefix('t') {
        Some(tick) => (tick.parse().ok()?, 0),
        None => {
            let (tick, index) = rest.strip_prefix('s')?.split_once('.')?;
            (
                tick.parse().ok()?,
                index.parse::<u32>().ok()?.checked_add(1)?,
            )
        }
    };
    let spelled = match position {
        (tick, 0) => format!("{job}:t{tick}"),
        (tick, slot) => format!("{job}:s{tick}.{}", slot - 1),
    };
    (spelled == run).then_some(position)
}

/// [`job_attestation`] for a job receipt.
pub fn job_run_attestation<'a>(
    receipt: &'a JobReceipt,
    cluster: &str,
    key: &str,
    node: u64,
) -> eyre::Result<&'a AttestationDoc> {
    attestation_of(
        &receipt.job_attestations,
        &receipt.cluster,
        cluster,
        key,
        node,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;
    use serde_json::json;

    fn receipt() -> PipelineReceipt {
        PipelineReceipt {
            version: 1,
            cluster: "ab".repeat(32),
            app: "app-1".into(),
            run: "run-1".into(),
            pipeline: "etl".into(),
            release: "1.0.0".into(),
            pipeline_hash: "cd".repeat(32),
            modules: BTreeMap::from([("load".to_owned(), "ef".repeat(32))]),
            inputs: BTreeMap::from([(
                "data".to_owned(),
                vec![FileRef {
                    id: "01".repeat(32),
                    size: 7,
                    sha256: "02".repeat(32),
                }],
            )]),
            params: BTreeMap::from([("n".to_owned(), json!(3))]),
            state: "succeeded".into(),
            start_ts_ms: 1_700_000_000_000,
            end_ts_ms: 1_700_000_005_000,
            steps: BTreeMap::from([(
                "load".to_owned(),
                StepReceipt {
                    status: "succeeded".into(),
                    reason: None,
                    runs: vec![
                        RunEntry::Ran(Box::new(StepRunProof {
                            run: "run-1.load.0".into(),
                            step: "load".into(),
                            index: 0,
                            outcome: "done".into(),
                            attempt: 1,
                            node: Some(4),
                            job_key: Some("03".repeat(32)),
                            assignment_digest: Some("04".repeat(32)),
                            report_sha256: Some("05".repeat(32)),
                            signature: Some("06".repeat(64)),
                            outputs: vec![],
                            usage: ProofUsage::default(),
                            job: None,
                        })),
                        RunEntry::Cached(CachedRun {
                            index: 1,
                            cached: true,
                            cache_key: "07".repeat(32),
                        }),
                    ],
                },
            )]),
            cost_so_far: None,
            job_attestations: BTreeMap::new(),
        }
    }

    fn signed(sk: &ed25519_dalek::SigningKey, receipt: &PipelineReceipt) -> ReceiptAnswer {
        let receipt = serde_json::to_value(receipt).unwrap();
        ReceiptAnswer {
            signature: hex::encode(sk.sign(&receipt_message(&receipt)).to_bytes()),
            receipt,
            node: 4,
        }
    }

    #[test]
    fn a_receipt_verifies_under_its_key() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let key = sk.verifying_key().to_bytes();
        let got = verify_pipeline_receipt(&signed(&sk, &receipt()), &key).unwrap();
        assert_eq!(got, receipt());
    }

    #[test]
    fn another_key_or_a_changed_field_fails() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let key = sk.verifying_key().to_bytes();
        let answer = signed(&sk, &receipt());
        assert!(verify_pipeline_receipt(&answer, &[9; 32]).is_err());
        for (field, value) in [
            ("app", json!("app-2")),
            ("run", json!("run-2")),
            ("state", json!("failed")),
            ("endTsMs", json!(1)),
        ] {
            let mut forged = answer.clone();
            forged.receipt[field] = value;
            assert!(verify_pipeline_receipt(&forged, &key).is_err(), "{field}");
        }
        let mut forged = answer.clone();
        forged.receipt["steps"]["load"]["runs"][0]["jobKey"] = json!("08".repeat(32));
        assert!(verify_pipeline_receipt(&forged, &key).is_err());
        let mut forged = answer;
        forged.signature = "zz".into();
        assert!(verify_pipeline_receipt(&forged, &key).is_err());
    }

    /// The bytes a verifier in any language rebuilds from the receipt it was handed.
    #[test]
    fn the_signed_message_matches_the_published_vector() {
        let receipt = json!({
            "app": "a", "cluster": "c", "run": "r", "state": "succeeded", "version": 1,
        });
        assert_eq!(
            receipt_message(&receipt),
            b"calimero.pipeline.receipt.v1\0{\"app\":\"a\",\"cluster\":\"c\",\"run\":\"r\",\"state\":\"succeeded\",\"version\":1}"
        );
    }

    const JOB_SEED: [u8; 32] = [7; 32];

    fn job_output(n: u8) -> JobOutput {
        JobOutput {
            id: format!("{n:02x}").repeat(32),
            size: u64::from(n) * 10,
            sha256: format!("{:02x}", n + 1).repeat(32),
            segments: vec![format!("{:02x}", n + 2).repeat(32)],
        }
    }

    /// A version 2 receipt: step `load` ran once on job node 4, which signed its report.
    fn with_job(reason: Option<&str>, message: &str, log: Option<JobOutput>) -> PipelineReceipt {
        let sk = ed25519_dalek::SigningKey::from_bytes(&JOB_SEED);
        let outputs = if reason.is_some() {
            vec![]
        } else {
            vec![job_output(0x10), job_output(0x20)]
        };
        let result_sha256 = [0x33; 32];
        let usage = [11, 22, 33];
        let message_bytes = report_message(&ReportFields {
            assignment: &[0x44; 32],
            app: "app-1",
            run: "run-1.load.0",
            attempt: 2,
            reason,
            message,
            result_sha256: &result_sha256,
            outputs: &outputs,
            usage,
            log: log.as_ref(),
        })
        .unwrap();
        let mut r = receipt();
        r.version = RECEIPT_VERSION_JOBS;
        r.steps.get_mut("load").unwrap().runs = vec![RunEntry::Ran(Box::new(StepRunProof {
            run: "run-1.load.0".into(),
            step: "load".into(),
            index: 0,
            outcome: reason.map_or("done".to_owned(), |r| format!("failed:{r}")),
            attempt: 2,
            node: Some(4),
            job_key: Some(hex::encode(sk.verifying_key().to_bytes())),
            assignment_digest: Some("44".repeat(32)),
            report_sha256: Some(hex::encode(sha2::Sha256::digest(&message_bytes))),
            signature: Some(hex::encode(sk.sign(&message_bytes).to_bytes())),
            outputs: outputs
                .iter()
                .map(|o| FileRef {
                    id: o.id.clone(),
                    size: o.size,
                    sha256: o.sha256.clone(),
                })
                .collect(),
            usage: ProofUsage {
                cpu_micros: "11".into(),
                gib_micros: "22".into(),
                fuel: "33".into(),
            },
            job: Some(JobEvidence {
                result_sha256: hex::encode(result_sha256),
                message: message.to_owned(),
                segments: outputs.iter().map(|o| o.segments.clone()).collect(),
                log,
                assignment: None,
                reference: String::new(),
            }),
        }))];
        r
    }

    fn proof_mut(r: &mut PipelineReceipt) -> &mut StepRunProof {
        let RunEntry::Ran(p) = &mut r.steps.get_mut("load").unwrap().runs[0] else {
            panic!("a ran");
        };
        p
    }

    #[test]
    fn a_job_signed_report_verifies_and_names_its_key_and_node() {
        let key = hex::encode(
            ed25519_dalek::SigningKey::from_bytes(&JOB_SEED)
                .verifying_key()
                .to_bytes(),
        );
        for r in [
            with_job(None, "", None),
            with_job(None, "", Some(job_output(0x50))),
            with_job(Some("app-error"), "the input was empty", None),
            with_job(Some("fuel"), "", None),
        ] {
            assert_eq!(
                verify_job_reports(&r).unwrap(),
                BTreeMap::from([(key.clone(), 4)])
            );
        }
    }

    #[test]
    fn anything_the_job_did_not_sign_is_refused() {
        type Edit = (&'static str, fn(&mut StepRunProof));
        let edits: [Edit; 15] = [
            ("signature", |p| p.signature = Some("06".repeat(64))),
            ("job key", |p| {
                p.job_key = Some(hex::encode(
                    ed25519_dalek::SigningKey::from_bytes(&[8; 32])
                        .verifying_key()
                        .to_bytes(),
                ))
            }),
            ("assignment", |p| {
                p.assignment_digest = Some("45".repeat(32))
            }),
            ("attempt", |p| p.attempt = 3),
            ("outcome", |p| p.outcome = "failed:trap".into()),
            ("output id", |p| p.outputs[0].id = "11".repeat(32)),
            ("output size", |p| p.outputs[0].size += 1),
            ("output hash", |p| p.outputs[1].sha256 = "99".repeat(32)),
            ("output order", |p| p.outputs.swap(0, 1)),
            ("dropped output", |p| {
                p.outputs.pop();
                p.job.as_mut().unwrap().segments.pop();
            }),
            ("segment", |p| {
                p.job.as_mut().unwrap().segments[0][0] = "77".repeat(32)
            }),
            ("result", |p| {
                p.job.as_mut().unwrap().result_sha256 = "34".repeat(32)
            }),
            ("usage", |p| p.usage.fuel = "34".into()),
            ("report hash", |p| p.report_sha256 = Some("00".repeat(32))),
            ("evidence", |p| p.job = None),
        ];
        for (what, edit) in edits {
            let mut r = with_job(None, "", None);
            edit(proof_mut(&mut r));
            assert!(verify_job_reports(&r).is_err(), "{what}");
        }
        let mut r = with_job(Some("trap"), "boom", None);
        proof_mut(&mut r).job.as_mut().unwrap().message = "bang".into();
        assert!(verify_job_reports(&r).is_err(), "message");
        let mut r = with_job(None, "", Some(job_output(0x50)));
        proof_mut(&mut r).job.as_mut().unwrap().log = None;
        assert!(verify_job_reports(&r).is_err(), "log");
    }

    #[test]
    fn a_proof_is_bound_to_its_run_step_and_index() {
        let mut r = with_job(None, "", None);
        r.run = "run-2".into();
        assert!(
            verify_job_reports(&r).is_err(),
            "another pipeline run's proof"
        );
        let mut r = with_job(None, "", None);
        proof_mut(&mut r).index = 1;
        assert!(verify_job_reports(&r).is_err(), "another index");
        let mut r = with_job(None, "", None);
        let runs = r.steps.remove("load").unwrap();
        let _prev = r.steps.insert("other".into(), runs);
        assert!(verify_job_reports(&r).is_err(), "another step");
    }

    #[test]
    fn a_wall_capped_timeout_carries_its_jobs_signed_report_and_usage() {
        let r = with_job(Some("timeout"), "", None);
        assert_eq!(proof_mut(&mut r.clone()).outcome, "failed:timeout");
        assert_eq!(verify_job_reports(&r).unwrap().len(), 1);
        // The usage the proof states is what the job signed, to the unit.
        let mut changed = r.clone();
        proof_mut(&mut changed).usage.fuel = "34".into();
        assert!(
            verify_job_reports(&changed).is_err(),
            "usage it did not sign"
        );
        // A report signed for another reason does not prove a timeout.
        let mut other = with_job(Some("trap"), "", None);
        proof_mut(&mut other).outcome = "failed:timeout".into();
        assert!(verify_job_reports(&other).is_err(), "a trap report");
        // Only `timeout` among the leader's reasons may carry one.
        let mut quota = r;
        proof_mut(&mut quota).outcome = "failed:quota".into();
        assert!(
            verify_job_reports(&quota).is_err(),
            "a quota final names no report"
        );
    }

    #[test]
    fn a_leader_ended_run_names_no_report_outputs_or_usage() {
        let leader = |outcome: &str| {
            let mut r = with_job(None, "", None);
            let p = proof_mut(&mut r);
            p.outcome = outcome.into();
            (p.signature, p.report_sha256, p.job) = (None, None, None);
            p.outputs.clear();
            p.usage = ProofUsage {
                cpu_micros: "0".into(),
                gib_micros: "0".into(),
                fuel: "0".into(),
            };
            r
        };
        for outcome in ["failed:lost", "failed:timeout", "failed:quota", "cancelled"] {
            assert_eq!(
                verify_job_reports(&leader(outcome)).unwrap(),
                BTreeMap::new(),
                "{outcome}"
            );
        }
        let mut r = leader("failed:lost");
        proof_mut(&mut r).outputs.push(FileRef {
            id: "10".repeat(32),
            size: 1,
            sha256: "11".repeat(32),
        });
        assert!(verify_job_reports(&r).is_err(), "outputs without a report");
        let mut r = leader("failed:lost");
        proof_mut(&mut r).usage.fuel = "5".into();
        assert!(verify_job_reports(&r).is_err(), "usage without a report");
        assert!(
            verify_job_reports(&leader("done")).is_err(),
            "done without a report"
        );
        assert!(
            verify_job_reports(&leader("failed:fuel")).is_err(),
            "a job's failure without its report"
        );
        assert!(
            verify_job_reports(&leader("failed:nonsense")).is_err(),
            "a reason no run ends with"
        );
        assert!(
            verify_job_reports(&leader("exploded")).is_err(),
            "not an outcome"
        );
    }

    #[test]
    fn only_a_version_2_receipt_carries_job_reports() {
        let mut r = with_job(None, "", None);
        r.version = RECEIPT_VERSION_SIGNED;
        assert!(verify_job_reports(&r).is_err());
    }

    /// The bytes a job node signs, which a verifier in any language rebuilds from a receipt.
    #[test]
    fn the_report_message_matches_the_published_vector() {
        let outputs = [job_output(0x10)];
        let log = job_output(0x50);
        let m = report_message(&ReportFields {
            assignment: &[0x44; 32],
            app: "a",
            run: "r.s.0",
            attempt: 1,
            reason: Some("trap"),
            message: "m",
            result_sha256: &[0x33; 32],
            outputs: &outputs,
            usage: [1, 2, 3],
            log: Some(&log),
        })
        .unwrap();
        let mut want = b"calimero.compute.report.v1\0".to_vec();
        want.extend([0x44; 32]);
        want.extend(b"\0\0\0\x01a\0\0\0\x05r.s.0\0\0\0\x01\x01\0\0\0\x04trap\0\0\0\x01m");
        want.extend([0x33; 32]);
        want.extend(1u32.to_be_bytes());
        let o = &outputs[0];
        want.extend(hex::decode(&o.id).unwrap());
        want.extend(o.size.to_be_bytes());
        want.extend(hex::decode(&o.sha256).unwrap());
        want.extend(1u32.to_be_bytes());
        want.extend(hex::decode(&o.segments[0]).unwrap());
        for n in [1u64, 2, 3] {
            want.extend(n.to_be_bytes());
        }
        want.extend(b"calimero.compute.report.log.v1\0");
        want.extend([0x50; 32]);
        want.extend(800u64.to_be_bytes());
        want.extend([0x51; 32]);
        want.extend(1u32.to_be_bytes());
        want.extend([0x52; 32]);
        assert_eq!(m, want);
    }

    #[test]
    fn each_steps_runs_are_listed_once_in_index_order() {
        let cached = |index| {
            RunEntry::Cached(CachedRun {
                index,
                cached: true,
                cache_key: "07".repeat(32),
            })
        };
        let mut r = with_job(None, "", None);
        r.steps.get_mut("load").unwrap().runs.push(cached(1));
        assert!(verify_job_reports(&r).is_ok());
        let mut gap = r.clone();
        gap.steps.get_mut("load").unwrap().runs[1] = cached(2);
        assert!(verify_job_reports(&gap).is_err(), "a run left out");
        let mut twice = r.clone();
        twice.steps.get_mut("load").unwrap().runs[1] = cached(0);
        assert!(verify_job_reports(&twice).is_err(), "a run listed twice");
        let mut not_cached = r;
        not_cached.steps.get_mut("load").unwrap().runs[1] = RunEntry::Cached(CachedRun {
            index: 1,
            cached: false,
            cache_key: "07".repeat(32),
        });
        assert!(
            verify_job_reports(&not_cached).is_err(),
            "a cached entry that says it was not"
        );
    }

    /// Past 2^53 two spellings of a number canonicalize alike; the receipt answered is the one signed.
    #[test]
    fn a_verified_receipt_is_the_one_signed() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let key = sk.verifying_key().to_bytes();
        let mut answer = signed(&sk, &receipt());
        answer.receipt["params"]["n"] = json!(9_007_199_254_740_993_u64);
        answer.signature = hex::encode(sk.sign(&receipt_message(&answer.receipt)).to_bytes());
        let mut other = answer.clone();
        other.receipt["params"]["n"] = json!(9_007_199_254_740_992_u64);
        let got = verify_pipeline_receipt(&answer, &key).unwrap();
        assert_eq!(got, verify_pipeline_receipt(&other, &key).unwrap());
        assert_eq!(got.params["n"], json!(9_007_199_254_740_992_u64));
    }

    /// A job reports a cancel it stopped at as failed with reason `cancelled`, however the run ends.
    #[test]
    fn a_cancel_the_job_reported_verifies_under_either_outcome() {
        for outcome in ["failed:cancelled", "cancelled"] {
            let mut r = with_job(Some("cancelled"), "", None);
            proof_mut(&mut r).outcome = outcome.into();
            assert!(verify_job_reports(&r).is_ok(), "{outcome}");
        }
    }

    #[test]
    fn a_job_attestation_must_name_its_key_node_cluster_and_identity() {
        let key = "aa".repeat(32);
        let doc = AttestationDoc {
            quote: String::new(),
            transport_key: "00".repeat(32),
            app_hash: "00".repeat(32),
            nonce: "01".repeat(32),
            release: crate::attest::Release {
                version: "1.0.0".into(),
                profile: "mock".into(),
            },
            cluster: "eu-1".into(),
            node: 4,
            mock: true,
            receipt_key: None,
            governance: None,
            kms: None,
            job_key: Some(key.clone()),
            cluster_identity: Some("ab".repeat(32)),
            interval: None,
            scratch: None,
        };
        let mut r = receipt();
        let _prev = r.job_attestations.insert(key.clone(), doc.clone());
        assert!(job_attestation(&r, "eu-1", &key, 4).is_ok());
        assert!(
            job_attestation(&r, "eu-1", &"bb".repeat(32), 4).is_err(),
            "no attestation for the key"
        );
        assert!(
            job_attestation(&r, "eu-1", &key, 5).is_err(),
            "another node"
        );
        assert!(
            job_attestation(&r, "eu-2", &key, 4).is_err(),
            "another cluster"
        );
        let mut other_key = r.clone();
        other_key.job_attestations.get_mut(&key).unwrap().job_key = Some("bb".repeat(32));
        assert!(
            job_attestation(&other_key, "eu-1", &key, 4).is_err(),
            "another key's attestation"
        );
        let mut other_identity = r.clone();
        other_identity.cluster = "cd".repeat(32);
        assert!(
            job_attestation(&other_identity, "eu-1", &key, 4).is_err(),
            "another cluster identity"
        );
        let mut no_identity = r;
        no_identity
            .job_attestations
            .get_mut(&key)
            .unwrap()
            .cluster_identity = None;
        assert!(
            job_attestation(&no_identity, "eu-1", &key, 4).is_err(),
            "no cluster identity"
        );
    }

    fn file(n: u8) -> FileRef {
        FileRef {
            id: format!("{n:02x}").repeat(32),
            size: u64::from(n),
            sha256: format!("{:02x}", n + 1).repeat(32),
        }
    }

    /// The assignment a job run is signed for: the job's own module, its yaml as the one input.
    fn assignment() -> JobAssignment {
        JobAssignment {
            method: "run".into(),
            args_sha256: "55".repeat(32),
            bundle: "12".repeat(32),
            caller: "05".into(),
            owner: "owner".into(),
            start_ts_ms: "1700000000000".into(),
            fuel: "1000".into(),
            memory_mib: 64,
            wall_secs: 5,
            inputs: vec![file(1)],
        }
    }

    /// The proof a job node signed for run `run`, ended `reason` (none for done).
    fn signed_proof(run: &str, seed: u8, node: u64, reason: Option<&str>) -> StepRunProof {
        signed_proof_of(run, seed, node, reason, assignment())
    }

    /// [`signed_proof`] for a run of `assignment`.
    fn signed_proof_of(
        run: &str,
        seed: u8,
        node: u64,
        reason: Option<&str>,
        assignment: JobAssignment,
    ) -> StepRunProof {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        let outputs: Vec<JobOutput> = if reason.is_some() {
            vec![]
        } else {
            vec![job_output(0x10)]
        };
        let result_sha256 = [0x33; 32];
        let digest: [u8; 32] =
            sha2::Sha256::digest(job_assignment_message("app-1", run, 1, &assignment).unwrap())
                .into();
        let bytes = report_message(&ReportFields {
            assignment: &digest,
            app: "app-1",
            run,
            attempt: 1,
            reason,
            message: "",
            result_sha256: &result_sha256,
            outputs: &outputs,
            usage: [11, 22, 33],
            log: None,
        })
        .unwrap();
        StepRunProof {
            run: run.into(),
            step: if run.contains(":t") {
                String::new()
            } else {
                "load".into()
            },
            index: run
                .rsplit_once(":t")
                .and_then(|(_, tick)| tick.parse().ok())
                .unwrap_or(0),
            outcome: reason.map_or("done".to_owned(), |r| format!("failed:{r}")),
            attempt: 1,
            node: Some(node),
            job_key: Some(hex::encode(sk.verifying_key().to_bytes())),
            assignment_digest: Some(hex::encode(digest)),
            report_sha256: Some(hex::encode(sha2::Sha256::digest(&bytes))),
            signature: Some(hex::encode(sk.sign(&bytes).to_bytes())),
            outputs: outputs
                .iter()
                .map(|o| FileRef {
                    id: o.id.clone(),
                    size: o.size,
                    sha256: o.sha256.clone(),
                })
                .collect(),
            usage: ProofUsage {
                cpu_micros: "11".into(),
                gib_micros: "22".into(),
                fuel: "33".into(),
            },
            job: Some(JobEvidence {
                result_sha256: hex::encode(result_sha256),
                message: String::new(),
                segments: outputs.iter().map(|o| o.segments.clone()).collect(),
                log: None,
                reference: assignment.method.clone(),
                assignment: Some(assignment),
            }),
        }
    }

    /// An ended version 2 job receipt: tick 0 on node 4, then one step on node 5 of tick 0.
    fn job_receipt() -> JobReceipt {
        JobReceipt {
            version: RECEIPT_VERSION_JOBS,
            cluster: "ab".repeat(32),
            app: "app-1".into(),
            job: "j1-3-0".into(),
            release: "com.test.app@1.0.0".into(),
            runner: "run".into(),
            state: "finished".into(),
            reason: None,
            created_ts_ms: 1_700_000_000_000,
            submitter: "05".into(),
            owner: "owner".into(),
            yaml: file(1),
            inputs: vec![file(3), file(5)],
            modules: BTreeMap::from([("self".to_owned(), "12".repeat(32))]),
            deliveries: vec![Delivered {
                index: 0,
                name: "out.csv".into(),
                file: file(7),
            }],
            runs: vec![
                signed_proof("j1-3-0:t0", 7, 4, None),
                signed_proof("j1-3-0:s0.0", 8, 5, None),
                signed_proof("j1-3-0:t1", 7, 4, None),
            ],
            usage: JobUsage {
                fuel: "100".into(),
                wall_ms: "2000".into(),
            },
            job_attestations: BTreeMap::new(),
        }
    }

    const EXPECT: JobExpect<'static> = JobExpect {
        app: "app-1",
        job: "j1-3-0",
        min_version: RECEIPT_VERSION_SIGNED,
    };

    fn job_signed(sk: &ed25519_dalek::SigningKey, receipt: &JobReceipt) -> ReceiptAnswer {
        let receipt = serde_json::to_value(receipt).unwrap();
        ReceiptAnswer {
            signature: hex::encode(sk.sign(&job_receipt_message(&receipt)).to_bytes()),
            receipt,
            node: 4,
        }
    }

    #[test]
    fn a_job_receipt_verifies_under_its_key_and_only_under_its_domain() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let key = sk.verifying_key().to_bytes();
        let answer = job_signed(&sk, &job_receipt());
        assert_eq!(
            verify_signed_job_receipt(&answer, &key, &EXPECT).unwrap(),
            job_receipt()
        );
        assert!(
            verify_signed_job_receipt(&answer, &[9; 32], &EXPECT).is_err(),
            "another key"
        );
        // A pipeline receipt's signature over the same JSON is not a job receipt's.
        let mut cross = answer.clone();
        cross.signature = hex::encode(sk.sign(&receipt_message(&answer.receipt)).to_bytes());
        assert!(
            verify_signed_job_receipt(&cross, &key, &EXPECT).is_err(),
            "another domain"
        );
        for (field, value) in [
            ("app", json!("app-2")),
            ("job", json!("j9-9-9")),
            ("state", json!("failed")),
            ("release", json!("com.test.app@9.9.9")),
        ] {
            let mut forged = answer.clone();
            forged.receipt[field] = value;
            assert!(
                verify_signed_job_receipt(&forged, &key, &EXPECT).is_err(),
                "{field}"
            );
        }
        let mut forged = answer.clone();
        forged.receipt["deliveries"][0]["file"]["sha256"] = json!("00".repeat(32));
        assert!(
            verify_signed_job_receipt(&forged, &key, &EXPECT).is_err(),
            "a delivered file"
        );
        let mut forged = answer;
        forged.receipt["modules"]["self"] = json!("00".repeat(32));
        assert!(
            verify_signed_job_receipt(&forged, &key, &EXPECT).is_err(),
            "a module hash"
        );
    }

    #[test]
    fn a_job_receipt_is_held_to_the_app_job_and_version_its_caller_expects() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
        let key = sk.verifying_key().to_bytes();
        let signed = |edit: fn(&mut JobReceipt)| {
            let mut r = job_receipt();
            edit(&mut r);
            job_signed(&sk, &r)
        };
        let held = |answer: &ReceiptAnswer, expect: JobExpect<'_>| {
            verify_signed_job_receipt(answer, &key, &expect).is_ok()
        };
        let own = signed(|_| ());
        assert!(held(
            &own,
            JobExpect {
                min_version: 2,
                ..EXPECT
            }
        ));
        assert!(
            !held(
                &own,
                JobExpect {
                    job: "j2-3-0",
                    ..EXPECT
                }
            ),
            "another job"
        );
        assert!(
            !held(
                &own,
                JobExpect {
                    app: "app-2",
                    ..EXPECT
                }
            ),
            "another app"
        );
        let v1 = signed(|r| r.version = RECEIPT_VERSION_SIGNED);
        assert!(held(&v1, EXPECT));
        assert!(
            !held(
                &v1,
                JobExpect {
                    min_version: 2,
                    ..EXPECT
                }
            ),
            "below min"
        );
        let v3 = signed(|r| r.version = 3);
        assert!(!held(&v3, EXPECT), "an unknown version");
    }

    #[test]
    fn a_job_receipts_runs_verify_and_name_each_key_and_node() {
        let keys = verify_job_runs(&job_receipt()).unwrap();
        let key = |seed: u8| {
            hex::encode(
                ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
                    .verifying_key()
                    .to_bytes(),
            )
        };
        assert_eq!(keys, BTreeMap::from([(key(7), 4), (key(8), 5)]));
    }

    #[test]
    fn a_job_receipts_runs_are_the_jobs_own_each_listed_once_in_start_order() {
        type Edit = fn(&mut JobReceipt);
        let edits: [(&str, Edit); 12] = [
            ("another job's run", |r| r.job = "j2-3-0".into()),
            ("a run out of order", |r| r.runs.swap(0, 2)),
            ("a run listed twice", |r| r.runs[2] = r.runs[0].clone()),
            ("an id that is no run's", |r| {
                r.runs[1].run = "j1-3-0:x0".into()
            }),
            ("a leading zero, signed", |r| {
                r.runs[1] = signed_proof("j1-3-0:s00.0", 8, 5, None)
            }),
            ("a signed id that is no run's", |r| {
                r.runs[1] = signed_proof("j1-3-0:s0", 8, 5, None)
            }),
            ("a plain id", |r| r.runs[1].run = "j1-3-0".into()),
            ("a pipeline run's id", |r| {
                r.runs[1].run = "j1-3-0.s0.0".into()
            }),
            ("version 1", |r| r.version = RECEIPT_VERSION_SIGNED),
            ("a tick with another tick's index", |r| r.runs[0].index = 5),
            ("a step with another step's index", |r| r.runs[1].index = 1),
            ("a tick that names a step", |r| {
                r.runs[0].step = "load".into()
            }),
        ];
        for (what, edit) in edits {
            let mut r = job_receipt();
            edit(&mut r);
            assert!(verify_job_runs(&r).is_err(), "{what}");
        }
    }

    #[test]
    fn a_job_run_proof_is_held_to_what_its_job_node_signed() {
        for (what, edit) in [
            (
                "signature",
                (|p: &mut StepRunProof| p.signature = Some("06".repeat(64)))
                    as fn(&mut StepRunProof),
            ),
            ("usage", |p| p.usage.fuel = "34".into()),
            ("attempt", |p| p.attempt = 2),
            ("output", |p| p.outputs[0].size += 1),
            ("evidence", |p| p.job = None),
        ] {
            let mut r = job_receipt();
            edit(&mut r.runs[1]);
            assert!(verify_job_runs(&r).is_err(), "{what}");
        }
        // The run a report names is the run the receipt lists: a report moved to another id fails.
        let mut r = job_receipt();
        let moved = r.runs[1].clone();
        r.runs[2] = StepRunProof {
            run: "j1-3-0:t1".into(),
            ..moved
        };
        assert!(
            verify_job_runs(&r).is_err(),
            "a report moved to another run"
        );
    }

    #[test]
    fn a_job_run_is_held_to_the_assignment_its_digest_names() {
        let wrong_module = JobAssignment {
            bundle: "99".repeat(32),
            ..assignment()
        };
        let swapped_input = JobAssignment {
            inputs: vec![file(40)],
            ..assignment()
        };
        for (what, assignment) in [
            ("a module the receipt does not pin", wrong_module),
            ("a swapped input", swapped_input),
        ] {
            let mut r = job_receipt();
            r.runs[1] = signed_proof_of("j1-3-0:s0.0", 8, 5, None, assignment);
            assert!(verify_job_runs(&r).is_err(), "{what}");
        }
        for (what, edit) in [
            (
                "no assignment evidence",
                (|p: &mut StepRunProof| p.job.as_mut().unwrap().assignment = None)
                    as fn(&mut StepRunProof),
            ),
            ("evidence that is not what was hashed", |p| {
                p.job.as_mut().unwrap().assignment.as_mut().unwrap().method = "other".into()
            }),
            ("a digest the evidence does not hash to", |p| {
                p.assignment_digest = Some("45".repeat(32))
            }),
        ] {
            let mut r = job_receipt();
            edit(&mut r.runs[1]);
            assert!(verify_job_runs(&r).is_err(), "{what}");
        }
        let mut r = job_receipt();
        r.modules.clear();
        assert!(verify_job_runs(&r).is_err(), "no module pinned");
    }

    #[test]
    fn a_job_run_is_held_to_the_module_method_caller_and_owner_of_its_start() {
        let other = || JobAssignment {
            bundle: "99".repeat(32),
            ..assignment()
        };
        let pinned = |reference: &str| {
            let mut r = job_receipt();
            r.modules.insert("com.x@1.0.0".into(), "99".repeat(32));
            r.runs[1] = signed_proof_of("j1-3-0:s0.0", 8, 5, None, other());
            r.runs[1].job.as_mut().unwrap().reference = reference.into();
            r
        };
        assert!(verify_job_runs(&pinned("com.x@1.0.0:run")).is_ok());
        for (what, r) in [
            ("another pinned module", pinned("run")),
            ("a module that is not pinned", pinned("com.y@1.0.0:run")),
            ("another method", pinned("com.x@1.0.0:other")),
            ("a malformed reference", pinned("com.x:run")),
        ] {
            assert!(verify_job_runs(&r).is_err(), "{what}");
        }
        for (what, edit) in [
            (
                "another caller",
                (|r: &mut JobReceipt| r.submitter = "06".into()) as fn(&mut JobReceipt),
            ),
            ("another owner", |r| r.owner = "someone".into()),
            ("no submitter", |r| r.submitter.clear()),
            ("no reference", |r| {
                r.runs[1].job.as_mut().unwrap().reference.clear()
            }),
        ] {
            let mut r = job_receipt();
            edit(&mut r);
            assert!(verify_job_runs(&r).is_err(), "{what}");
        }
    }

    #[test]
    fn a_run_may_read_an_earlier_runs_output_and_no_later_ones() {
        let reads = |file: FileRef| JobAssignment {
            inputs: vec![file],
            ..assignment()
        };
        let mut r = job_receipt();
        let earlier = r.runs[0].outputs[0].clone();
        r.runs[1] = signed_proof_of("j1-3-0:s0.0", 8, 5, None, reads(earlier.clone()));
        assert!(verify_job_runs(&r).is_ok());
        r.runs[0] = signed_proof_of("j1-3-0:t0", 7, 4, None, reads(earlier));
        assert!(verify_job_runs(&r).is_err(), "a run reading its own output");
    }

    #[test]
    fn one_job_key_on_two_nodes_is_refused() {
        let mut r = job_receipt();
        r.runs[2] = signed_proof("j1-3-0:t1", 7, 9, None);
        assert!(verify_job_runs(&r).is_err());
    }

    #[test]
    fn a_run_the_leader_ended_names_no_report_in_a_job_receipt() {
        let mut r = job_receipt();
        let leader = StepRunProof {
            outcome: "failed:lost".into(),
            signature: None,
            report_sha256: None,
            job: None,
            outputs: vec![],
            usage: ProofUsage {
                cpu_micros: "0".into(),
                gib_micros: "0".into(),
                fuel: "0".into(),
            },
            ..r.runs[1].clone()
        };
        r.runs[1] = leader.clone();
        assert_eq!(verify_job_runs(&r).unwrap().len(), 1);
        r.runs[1].usage.fuel = "5".into();
        assert!(verify_job_runs(&r).is_err(), "usage without a report");
    }

    #[test]
    fn a_job_receipts_attestation_must_name_its_key_node_cluster_and_identity() {
        let key = "aa".repeat(32);
        let doc = AttestationDoc {
            quote: String::new(),
            transport_key: "00".repeat(32),
            app_hash: "00".repeat(32),
            nonce: "01".repeat(32),
            release: crate::attest::Release {
                version: "1.0.0".into(),
                profile: "mock".into(),
            },
            cluster: "eu-1".into(),
            node: 4,
            mock: true,
            receipt_key: None,
            governance: None,
            kms: None,
            job_key: Some(key.clone()),
            cluster_identity: Some("ab".repeat(32)),
            interval: None,
            scratch: None,
        };
        let mut r = job_receipt();
        let _prev = r.job_attestations.insert(key.clone(), doc);
        assert!(job_run_attestation(&r, "eu-1", &key, 4).is_ok());
        assert!(
            job_run_attestation(&r, "eu-1", &"bb".repeat(32), 4).is_err(),
            "no attestation"
        );
        assert!(
            job_run_attestation(&r, "eu-1", &key, 5).is_err(),
            "another node"
        );
        assert!(
            job_run_attestation(&r, "eu-2", &key, 4).is_err(),
            "another cluster"
        );
        let mut other = r.clone();
        other.cluster = "cd".repeat(32);
        assert!(
            job_run_attestation(&other, "eu-1", &key, 4).is_err(),
            "another identity"
        );
        let mut stolen = r;
        stolen.job_attestations.get_mut(&key).unwrap().job_key = Some("bb".repeat(32));
        assert!(
            job_run_attestation(&stolen, "eu-1", &key, 4).is_err(),
            "another key's"
        );
    }
}
