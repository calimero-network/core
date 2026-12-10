//! Generates `tests/fixtures/receipt-vectors.json`, the vectors every SDK tests its receipt
//! verification against, from this crate's own functions, and checks core accepts each one.
//! `UPDATE_RECEIPT_VECTORS=1 cargo test -p calimero-client --test receipt_vectors` rewrites the
//! file; without it the test fails while the committed file differs from what is built now.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::path::PathBuf;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use calimero_client::attest::{
    job_key_binding, job_scratch_binding, receipt_key_binding, verify_job_key, verify_receipt_key,
    AttestationDoc, Governance, KmsKeys, Policy, Release, MOCK_QUOTE_HEADER,
};
use calimero_client::receipt::{
    job_assignment_message, job_receipt_message, job_run_attestation, receipt_message,
    report_message, verify_job_reports, verify_job_runs, verify_pipeline_receipt,
    verify_signed_job_receipt, FileRef, JobAssignment, JobExpect, JobOutput, ReceiptAnswer,
    ReportFields,
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const UPDATE_VAR: &str = "UPDATE_RECEIPT_VECTORS"; // set to rewrite the committed file
const NONCE: [u8; 32] = [9; 32]; // the nonce of the receipt-key documents
const JOB_NONCE: [u8; 32] = [10; 32]; // the nonce of the job-key document
const NODE_1_SEED: u8 = 11; // signs as node 1 (its receipt key is in `nodes`)
const NODE_2_SEED: u8 = 22;
const CLUSTER: &str = "eu-shared-1";
const RELEASE: &str = "2.3.109";

fn hx(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(bytes)
}

fn sha(tag: &str) -> String {
    hx(Sha256::digest(tag.as_bytes()))
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn public(seed: u8) -> [u8; 32] {
    key(seed).verifying_key().to_bytes()
}

fn governance(value: Value) -> Governance {
    serde_json::from_value(value).unwrap()
}

fn governances() -> [Governance; 3] {
    [
        governance(json!({"releases": "owner", "appUpgrades": "owner", "outbound": "owner"})),
        governance(json!({
            "releases": "operator", "appUpgrades": "owner", "outbound": "operator",
            "deployments": "granted", "deployers": "owner", "signUp": "invite"
        })),
        governance(json!({
            "releases": "owner", "appUpgrades": "operator", "outbound": "owner", "signUp": "closed"
        })),
    ]
}

fn mock_quote(nonce: &[u8; 32], binding: [u8; 32]) -> String {
    let mut report = [0; 64];
    report[..32].copy_from_slice(nonce);
    report[32..].copy_from_slice(&binding);
    let quote = calimero_tee_attestation::generate_mock_attestation(report).quote_bytes;
    assert!(quote.starts_with(MOCK_QUOTE_HEADER));
    // The header and report data are all a verifier reads; the padding is left out.
    STANDARD.encode(&quote[..MOCK_QUOTE_HEADER.len() + 64])
}

fn release() -> Release {
    Release {
        version: RELEASE.into(),
        profile: "locked-read-only".into(),
    }
}

fn receipt_doc(binding: [u8; 32]) -> AttestationDoc {
    AttestationDoc {
        quote: mock_quote(&NONCE, binding),
        transport_key: hx([5; 32]),
        app_hash: hx([0; 32]),
        nonce: hx(NONCE),
        release: release(),
        cluster: CLUSTER.into(),
        node: 1,
        mock: true,
        receipt_key: Some(hx(public(NODE_1_SEED))),
        governance: Some(governances()[1].clone()),
        kms: None,
        job_key: None,
        cluster_identity: None,
        interval: None,
        scratch: None,
    }
}

fn unbound_binding(receipt_key: &[u8; 32], governance: &Governance) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"calimero.tee-attest.receipt-key.v2");
    h.update(receipt_key);
    h.update(Sha256::digest(governance.canonical()));
    h.finalize().into()
}

fn bindings() -> Vec<Value> {
    let mut out = vec![];
    let mut seed = 1u8;
    for (cluster, node) in [
        (CLUSTER, 1),
        (CLUSTER, 2),
        ("caf\u{e9}-cluster", 300_000),
        ("", 0),
    ] {
        for g in governances() {
            let receipt_key = [seed; 32];
            seed += 1;
            out.push(json!({
                "receiptKey": hx(receipt_key),
                "governance": g,
                "governanceCanonical": String::from_utf8(g.canonical()).unwrap(),
                "cluster": cluster,
                "node": node,
                "binding": hx(receipt_key_binding(&receipt_key, &g, cluster, node)),
            }));
        }
    }
    out
}

fn sign(receipt: &Value, node: u64, seed: u8) -> ReceiptAnswer {
    let signature = key(seed).sign(&receipt_message(receipt));
    ReceiptAnswer {
        receipt: receipt.clone(),
        node,
        signature: hx(signature.to_bytes()),
    }
}

/// A version 1 receipt whose `params` is the given JSON text, signed by node 1 as the node
/// would send it; answers the text of the whole answer.
fn answer_text(params: &str) -> String {
    let base = serde_json::to_string(&v1_receipt(json!(0))).unwrap();
    let text = base.replace("\"params\":0", &format!("\"params\":{params}"));
    let receipt: Value = serde_json::from_str(&text).unwrap();
    let signature = key(NODE_1_SEED).sign(&receipt_message(&receipt));
    format!(
        "{{\"receipt\":{text},\"node\":1,\"signature\":\"{}\"}}",
        hx(signature.to_bytes())
    )
}

fn v1_receipt(params: Value) -> Value {
    json!({
        "version": 1,
        "cluster": hx([0xab; 32]),
        "app": "app-1",
        "run": "run-1",
        "pipeline": "etl",
        "release": "1.0.0",
        "pipelineHash": hx([0xcd; 32]),
        "modules": {"load": hx([0xef; 32]), "self": hx([0x12; 32])},
        "inputs": {"data": [{"id": hx([1; 32]), "size": 7, "sha256": hx([2; 32])}]},
        "params": params,
        "state": "succeeded",
        "startTsMs": 1_700_000_000_000u64,
        "endTsMs": 1_700_000_005_000u64,
        "steps": {"load": {"status": "succeeded", "runs": [
            {
                "run": "run-1.load.0", "step": "load", "index": 0, "outcome": "done", "attempt": 1,
                "node": 4, "jobKey": hx([3; 32]), "assignmentDigest": hx([4; 32]),
                "reportSha256": hx([5; 32]), "signature": hx([6; 64]), "outputs": [],
                "usage": {"cpuMicros": "1", "gibMicros": "2", "fuel": "3"}
            },
            {"index": 1, "cached": true, "cacheKey": hx([7; 32])}
        ]}},
    })
}

fn output(tag: &str, size: u64, segments: usize) -> JobOutput {
    JobOutput {
        id: sha(&format!("{tag}.id")),
        size,
        sha256: sha(&format!("{tag}.sha256")),
        segments: (0..segments)
            .map(|i| sha(&format!("{tag}.segment.{i}")))
            .collect(),
    }
}

struct Report {
    assignment: [u8; 32],
    app: &'static str,
    run: &'static str,
    attempt: u32,
    reason: Option<&'static str>,
    message: &'static str,
    result_sha256: [u8; 32],
    outputs: Vec<JobOutput>,
    usage: [u64; 3],
    log: Option<JobOutput>,
}

impl Report {
    fn message_bytes(&self) -> Vec<u8> {
        report_message(&ReportFields {
            assignment: &self.assignment,
            app: self.app,
            run: self.run,
            attempt: self.attempt,
            reason: self.reason,
            message: self.message,
            result_sha256: &self.result_sha256,
            outputs: &self.outputs,
            usage: self.usage,
            log: self.log.as_ref(),
        })
        .unwrap()
    }

    fn vector(&self) -> Value {
        let bytes = self.message_bytes();
        json!({
            "assignment": hx(self.assignment),
            "app": self.app,
            "run": self.run,
            "attempt": self.attempt,
            "reason": self.reason,
            "message": self.message,
            "resultSha256": hx(self.result_sha256),
            "outputs": self.outputs,
            "usage": self.usage.map(|n| n.to_string()),
            "log": self.log,
            "messageHex": hx(&bytes),
            "sha256": hx(Sha256::digest(&bytes)),
        })
    }
}

fn digest(tag: &str) -> [u8; 32] {
    Sha256::digest(tag.as_bytes()).into()
}

fn reports() -> Vec<Report> {
    let base = |tag: &'static str| Report {
        assignment: digest(&format!("{tag}.assignment")),
        app: "app-1",
        run: "run-1.load.0",
        attempt: 1,
        reason: None,
        message: "",
        result_sha256: digest(&format!("{tag}.result")),
        outputs: vec![],
        usage: [1_500, 2_500, 3_500],
        log: None,
    };
    vec![
        Report {
            outputs: vec![output("a", 4096, 3), output("b", 70_000, 2)],
            ..base("done-two-outputs")
        },
        Report {
            outputs: vec![output("c", 12, 1)],
            log: Some(output("log", 300, 2)),
            ..base("done-with-log")
        },
        Report {
            reason: Some("app-error"),
            message: "invalid input: row 7",
            attempt: 2,
            ..base("app-error")
        },
        Report {
            reason: Some("fuel"),
            usage: [u64::MAX, 0, 18_446_744_073_709_551_000],
            ..base("fuel")
        },
        Report {
            app: "caf\u{e9}-app",
            run: "run-\u{fc}.\u{65e5}\u{672c}.0",
            reason: Some("trap"),
            message: "trap: \u{1f600} \u{fc}berlauf \u{65e5}\u{672c}\u{8a9e}",
            outputs: vec![output("d", 1, 1)],
            ..base("non-ascii")
        },
    ]
}

struct JobBinding {
    transport: [u8; 32],
    job: [u8; 32],
    release: &'static str,
    cluster: &'static str,
    node: u64,
    identity: Option<[u8; 32]>,
}

fn job_binding_cases() -> Vec<JobBinding> {
    let base = || JobBinding {
        transport: [0x31; 32],
        job: public(0x41),
        release: RELEASE,
        cluster: CLUSTER,
        node: 4,
        identity: Some([0x21; 32]),
    };
    vec![
        base(),
        JobBinding {
            release: "2.4.0-rc.1",
            ..base()
        },
        JobBinding {
            cluster: "caf\u{e9}-cluster",
            ..base()
        },
        JobBinding {
            node: 300_000,
            ..base()
        },
        JobBinding {
            identity: Some([0x22; 32]),
            ..base()
        },
        JobBinding {
            identity: None,
            ..base()
        },
        JobBinding {
            transport: [0x32; 32],
            job: public(0x42),
            ..base()
        },
    ]
}

fn job_binding_vectors() -> Vec<Value> {
    job_binding_cases()
        .iter()
        .map(|c| {
            let binding = job_key_binding(
                &c.transport,
                &c.job,
                c.release,
                c.cluster,
                c.node,
                c.identity.as_ref(),
            );
            json!({
                "transportKey": hx(c.transport),
                "jobKey": hx(c.job),
                "release": c.release,
                "cluster": c.cluster,
                "node": c.node,
                "clusterIdentity": c.identity.map(hx),
                "binding": hx(binding),
            })
        })
        .collect()
}

/// What a jobs quote binds when the job node names where it keeps its runs' files: each scratch
/// kind, with no KMS record, one key's and both keys' (mero-js's `jobScratchBinding`).
fn job_scratch_vectors() -> Vec<Value> {
    let inner = job_key_binding(
        &[0x31; 32],
        &public(0x41),
        RELEASE,
        CLUSTER,
        4,
        Some(&[0x21; 32]),
    );
    let evidence = |host: &str| {
        json!({
            "kmsHost": host,
            "release": "2.1.0",
            "profile": "locked-read-only",
            "mrtd": "aa".repeat(48),
            "rtmr0": "b0".repeat(48),
            "rtmr1": "b1".repeat(48),
            "rtmr2": "b2".repeat(48),
            "rtmr3": "00".repeat(48),
            "tcbStatus": "UpToDate",
            "quoteSha256": "cc".repeat(32),
            "verifiedAt": 1_796_000_000_u64,
            "mock": true,
        })
    };
    let cases = [
        ("memory", None),
        (
            "sealed",
            Some(json!({ "storage": evidence("kms.example:8443") })),
        ),
        (
            "kms-disk",
            Some(
                json!({ "storage": evidence("kms.example:8443"), "disk": evidence("kms-b.example") }),
            ),
        ),
    ];
    cases
        .into_iter()
        .map(|(scratch, kms)| {
            let keys: Option<KmsKeys> = kms.clone().map(|k| serde_json::from_value(k).unwrap());
            if let (Some(keys), Some(kms)) = (&keys, &kms) {
                assert_eq!(
                    &serde_json::to_value(keys).unwrap(),
                    kms,
                    "the record round-trips"
                );
            }
            json!({
                "inner": hx(inner),
                "scratch": scratch,
                "kms": kms,
                "binding": hx(job_scratch_binding(&inner, scratch, keys.as_ref())),
            })
        })
        .collect()
}

fn job_doc(job: [u8; 32], identity: [u8; 32], node: u64) -> AttestationDoc {
    let transport = [0x31; 32];
    let binding = job_key_binding(&transport, &job, RELEASE, CLUSTER, node, Some(&identity));
    AttestationDoc {
        quote: mock_quote(&JOB_NONCE, binding),
        transport_key: hx(transport),
        app_hash: hx([0; 32]),
        nonce: hx(JOB_NONCE),
        release: release(),
        cluster: CLUSTER.into(),
        node,
        mock: true,
        receipt_key: None,
        governance: None,
        kms: None,
        job_key: Some(hx(job)),
        cluster_identity: Some(hx(identity)),
        interval: None,
        scratch: None,
    }
}

/// The version 2 receipt: a done run signed by a job node, a cached run, and a run the leader
/// ended as lost.
fn job_receipt() -> Value {
    let identity = [0x21; 32];
    let job_seed = 0x41;
    let job_key = public(job_seed);
    let node = 4;
    let outputs = vec![output("load-a", 2048, 2), output("load-b", 9, 1)];
    let log = output("load-log", 120, 1);
    let report = Report {
        assignment: digest("load.assignment"),
        app: "app-1",
        run: "run-1.load.0",
        attempt: 1,
        reason: None,
        message: "",
        result_sha256: digest("load.result"),
        outputs: outputs.clone(),
        usage: [1_500, 2_500, 3_500],
        log: Some(log.clone()),
    };
    let message = report.message_bytes();
    let signature = key(job_seed).sign(&message);
    // An attempt that ran to its wall cap: the leader's `timeout` carries its signed report.
    let spin = Report {
        assignment: digest("spin.assignment"),
        app: "app-1",
        run: "run-1.spin.0",
        attempt: 1,
        reason: Some("timeout"),
        message: "",
        result_sha256: digest(""),
        outputs: Vec::new(),
        usage: [2_000_000, 125_000, 4_000_000_000],
        log: None,
    };
    let spin_message = spin.message_bytes();
    let spin_signature = key(job_seed).sign(&spin_message);
    let file = |o: &JobOutput| json!({"id": o.id, "size": o.size, "sha256": o.sha256});
    let doc = job_doc(job_key, identity, node);
    json!({
        "version": 2,
        "cluster": hx(identity),
        "app": "app-1",
        "run": "run-1",
        "pipeline": "etl",
        "release": "1.0.0",
        "pipelineHash": hx([0xcd; 32]),
        "modules": {
            "load": hx([0xef; 32]), "merge": hx([0xee; 32]), "self": hx([0x12; 32]),
            "spin": hx([0xed; 32]),
        },
        "inputs": {"data": [{"id": hx([1; 32]), "size": 7, "sha256": hx([2; 32])}]},
        "params": {},
        "state": "failed",
        "startTsMs": 1_700_000_000_000u64,
        "endTsMs": 1_700_000_005_000u64,
        "steps": {
            "load": {"status": "succeeded", "runs": [
                {
                    "run": "run-1.load.0", "step": "load", "index": 0, "outcome": "done",
                    "attempt": 1, "node": node, "jobKey": hx(job_key),
                    "assignmentDigest": hx(report.assignment),
                    "reportSha256": hx(Sha256::digest(&message)),
                    "signature": hx(signature.to_bytes()),
                    "outputs": outputs.iter().map(file).collect::<Vec<_>>(),
                    "usage": {"cpuMicros": "1500", "gibMicros": "2500", "fuel": "3500"},
                    "job": {
                        "resultSha256": hx(report.result_sha256),
                        "segments": outputs.iter().map(|o| o.segments.clone()).collect::<Vec<_>>(),
                        "log": log,
                    }
                },
                {"index": 1, "cached": true, "cacheKey": hx([7; 32])}
            ]},
            "merge": {"status": "failed", "reason": "lost", "runs": [
                {
                    "run": "run-1.merge.0", "step": "merge", "index": 0,
                    "outcome": "failed:lost", "attempt": 1, "node": 5, "jobKey": hx(public(0x42)),
                    "outputs": [],
                    "usage": {"cpuMicros": "0", "gibMicros": "0", "fuel": "0"}
                }
            ]},
            "spin": {"status": "failed", "reason": "timeout", "runs": [
                {
                    "run": "run-1.spin.0", "step": "spin", "index": 0,
                    "outcome": "failed:timeout", "attempt": 1, "node": node,
                    "jobKey": hx(job_key), "assignmentDigest": hx(spin.assignment),
                    "reportSha256": hx(Sha256::digest(&spin_message)),
                    "signature": hx(spin_signature.to_bytes()),
                    "outputs": [],
                    "usage": {"cpuMicros": "2000000", "gibMicros": "125000", "fuel": "4000000000"},
                    "job": {"resultSha256": hx(spin.result_sha256), "segments": []}
                }
            ]}
        },
        "jobAttestations": {hx(job_key): doc},
    })
}

fn sign_job(receipt: &Value, node: u64, seed: u8) -> ReceiptAnswer {
    let signature = key(seed).sign(&job_receipt_message(receipt));
    ReceiptAnswer {
        receipt: receipt.clone(),
        node,
        signature: hx(signature.to_bytes()),
    }
}

/// The assignment of a run of the job receipt: the module it ran and the files it read.
fn job_assignment(bundle: [u8; 32], inputs: Vec<FileRef>) -> JobAssignment {
    JobAssignment {
        method: "run".into(),
        args_sha256: sha("args"),
        bundle: hx(bundle),
        caller: hx([5, 0, 0, 0, 3, 0xab, 0xcd, 0xef]),
        owner: "owner-account".into(),
        start_ts_ms: "1700000000000".into(),
        fuel: "5000000".into(),
        memory_mib: 64,
        wall_secs: 30,
        inputs,
    }
}

/// A file named as the receipt's own lists name it: id and hash a repeated byte.
fn file_ref(id: u8, size: u64, sha256: u8) -> FileRef {
    FileRef {
        id: hx([id; 32]),
        size,
        sha256: hx([sha256; 32]),
    }
}

/// The file a proof of `tag` lists as its output.
fn output_file(tag: &str) -> FileRef {
    let o = output(&format!("{tag}-out"), 2048, 2);
    FileRef {
        id: o.id,
        size: o.size,
        sha256: o.sha256,
    }
}

/// Assignment digest messages: the bytes every SDK rebuilds from the assignment's fields.
fn assignment_messages() -> Vec<Value> {
    let base = tick0_assignment();
    let cases = [
        ("app-1", "j7-3-0:t0", 1, base.clone()),
        (
            "caf\u{e9}-app",
            "j-\u{fc}:s4294967295.7",
            u32::MAX,
            JobAssignment {
                method: "m\u{e9}thode \u{1f600}".into(),
                owner: "\u{65e5}\u{672c}".into(),
                start_ts_ms: u64::MAX.to_string(),
                fuel: "18446744073709551000".into(),
                memory_mib: u32::MAX,
                wall_secs: 0,
                inputs: vec![],
                ..base.clone()
            },
        ),
        ("app-1", "j7-3-0:s0.0", 2, step_assignment()),
        (
            "app-1",
            "j7-3-0:t1",
            1,
            JobAssignment {
                caller: String::new(),
                inputs: (1..=5).map(|n| file_ref(n, (1 << 53) - 1, n + 1)).collect(),
                ..base
            },
        ),
    ];
    cases
        .iter()
        .map(|(app, run, attempt, a)| {
            let bytes = job_assignment_message(app, run, *attempt, a).unwrap();
            json!({
                "app": app, "run": run, "attempt": attempt, "assignment": a,
                "messageHex": hx(&bytes), "sha256": hx(Sha256::digest(&bytes)),
            })
        })
        .collect()
}

/// The digest of the assignment of run `run`, attempt 1.
fn assignment_digest(run: &str, a: &JobAssignment) -> [u8; 32] {
    Sha256::digest(job_assignment_message("app-1", run, 1, a).unwrap()).into()
}

/// One job node's signed run proof, as a job receipt lists it, over `assignment`.
fn job_proof(
    run: &str,
    step: &str,
    index: u32,
    seed: u8,
    node: u64,
    tag: &str,
    assignment: &JobAssignment,
) -> Value {
    let outputs = vec![output(&format!("{tag}-out"), 2048, 2)];
    let report = Report {
        assignment: assignment_digest(run, assignment),
        app: "app-1",
        run: Box::leak(run.to_owned().into_boxed_str()),
        attempt: 1,
        reason: None,
        message: "",
        result_sha256: digest(&format!("{tag}.result")),
        outputs: outputs.clone(),
        usage: [1_500, 2_500, 3_500],
        log: None,
    };
    let message = report.message_bytes();
    let file = |o: &JobOutput| json!({"id": o.id, "size": o.size, "sha256": o.sha256});
    json!({
        "run": run, "step": step, "index": index, "outcome": "done", "attempt": 1,
        "node": node, "jobKey": hx(public(seed)), "assignmentDigest": hx(report.assignment),
        "reportSha256": hx(Sha256::digest(&message)),
        "signature": hx(key(seed).sign(&message).to_bytes()),
        "outputs": outputs.iter().map(file).collect::<Vec<_>>(),
        "usage": {"cpuMicros": "1500", "gibMicros": "2500", "fuel": "3500"},
        "job": {
            "resultSha256": hx(report.result_sha256),
            "segments": outputs.iter().map(|o| o.segments.clone()).collect::<Vec<_>>(),
            "assignment": assignment,
            "reference": if assignment.bundle == hx([0xef; 32]) { "com.test.load@2.0.0:run" } else { "run" },
        }
    })
}

/// Tick 0 runs the job's own module over its yaml.
fn tick0_assignment() -> JobAssignment {
    job_assignment([0x12; 32], vec![file_ref(1, 64, 2)])
}

/// The step runs the pinned `com.test.load` module over a job input and the tick's output.
fn step_assignment() -> JobAssignment {
    job_assignment([0xef; 32], vec![file_ref(3, 7, 4), output_file("t0")])
}

/// Tick 1 runs the job's own module over its yaml and the step's output.
fn tick1_assignment() -> JobAssignment {
    job_assignment([0x12; 32], vec![file_ref(1, 64, 2), output_file("s00")])
}

/// The version 2 receipt of a finished job: a tick and a step signed by job node 4, a step the
/// leader ended as lost on node 5, and a second tick.
fn job_run_receipt() -> Value {
    job_run_receipt_of("owner-account")
}

/// [`job_run_receipt`] of an app whose owner at submit was `owner`.
fn job_run_receipt_of(owner: &str) -> Value {
    let owned = |a: JobAssignment| JobAssignment {
        owner: owner.into(),
        ..a
    };
    let identity = [0x21; 32];
    let node = 4;
    let doc = job_doc(public(0x41), identity, node);
    let lost = json!({
        "run": "j7-3-0:s0.1", "step": "merge", "index": 1, "outcome": "failed:lost", "attempt": 1,
        "node": 5, "jobKey": hx(public(0x42)), "outputs": [],
        "usage": {"cpuMicros": "0", "gibMicros": "0", "fuel": "0"}
    });
    json!({
        "version": 2,
        "cluster": hx(identity),
        "app": "app-1",
        "job": "j7-3-0",
        "release": "com.test.etl@1.0.0",
        "runner": "run",
        "state": "finished",
        "createdTsMs": 1_700_000_000_000u64,
        "submitter": hx([5, 0, 0, 0, 3, 0xab, 0xcd, 0xef]),
        "owner": owner,
        "yaml": {"id": hx([1; 32]), "size": 64, "sha256": hx([2; 32])},
        "inputs": [
            {"id": hx([3; 32]), "size": 7, "sha256": hx([4; 32])},
            {"id": hx([5; 32]), "size": 9, "sha256": hx([6; 32])},
        ],
        "modules": {"self": hx([0x12; 32]), "com.test.load@2.0.0": hx([0xef; 32])},
        "deliveries": [
            {"index": 0, "name": "report.csv", "file": {"id": hx([7; 32]), "size": 11, "sha256": hx([8; 32])}},
            {"index": 1, "name": "caf\u{e9}.txt", "file": {"id": hx([9; 32]), "size": 1, "sha256": hx([10; 32])}},
            {"index": 2, "name": "\u{1}\"\\\u{7f}\u{2028}\u{8}\u{c}\n\r\t\u{1f600}", "file": {"id": hx([11; 32]), "size": 2, "sha256": hx([12; 32])}},
        ],
        "runs": [
            job_proof("j7-3-0:t0", "", 0, 0x41, node, "t0", &owned(tick0_assignment())),
            job_proof("j7-3-0:s0.0", "load", 0, 0x41, node, "s00", &owned(step_assignment())),
            lost,
            job_proof("j7-3-0:t1", "", 1, 0x41, node, "t1", &owned(tick1_assignment())),
        ],
        "usage": {"fuel": "100000", "wallMs": "2000"},
        "jobAttestations": {hx(public(0x41)): doc},
    })
}

fn edited(receipt: &Value, edit: impl FnOnce(&mut Value)) -> Value {
    let mut r = receipt.clone();
    edit(&mut r);
    r
}

/// A receipt whose owner is spelled with the Kelvin sign where its runs name the letter K: equal
/// as Unicode text under canonical equivalence, not as the code units a verifier compares.
fn job_run_refusal_of_owner_in_kelvin(expect: &Value) -> Value {
    let mut r = job_run_receipt_of("ownerK");
    r["owner"] = json!("owner\u{212A}");
    json!({"what": "an owner spelled with the Kelvin sign where the runs name the letter K", "stage": "runs", "expect": expect, "answer": sign_job(&r, 1, NODE_1_SEED)})
}

/// Receipts a verifier must refuse, each with the stage it is refused at: `signature` when the
/// node's signature no longer covers it, `runs` when the node signed it but its runs do not hold.
fn job_run_refusals(receipt: &Value, answer: &ReceiptAnswer) -> Vec<Value> {
    let expect = job_run_expect();
    let forged = |what: &str, edit: &dyn Fn(&mut Value)| {
        let mut a = answer.clone();
        edit(&mut a.receipt);
        json!({"what": what, "stage": "signature", "expect": expect, "answer": a})
    };
    let resigned = |what: &str, edit: &dyn Fn(&mut Value)| {
        let r = edited(receipt, |r| edit(r));
        json!({"what": what, "stage": "runs", "expect": expect, "answer": sign_job(&r, 1, NODE_1_SEED)})
    };
    let resigned_signed = |what: &str, edit: &dyn Fn(&mut Value)| {
        let r = edited(receipt, |r| edit(r));
        json!({"what": what, "stage": "signature", "expect": expect, "answer": sign_job(&r, 1, NODE_1_SEED)})
    };
    let held_to = |what: &str, held: Value, a: &ReceiptAnswer| json!({"what": what, "stage": "signature", "expect": held, "answer": a});
    let v1 = sign_job(
        &edited(receipt, |r| r["version"] = json!(1)),
        1,
        NODE_1_SEED,
    );
    let mut cross = answer.clone();
    cross.signature = hx(key(NODE_1_SEED).sign(&receipt_message(receipt)).to_bytes());
    let spelled = |text: &str| {
        let what = format!("a run id spelled {text:?}");
        let text = format!("j7-3-0:{text}");
        resigned(&what, &move |r| r["runs"][0]["run"] = json!(text))
    };
    let mut refused = vec![
        forged("the end state", &|r| r["state"] = json!("failed")),
        forged("the release", &|r| {
            r["release"] = json!("com.test.etl@9.9.9")
        }),
        forged("a delivered file", &|r| {
            r["deliveries"][0]["file"]["sha256"] = json!(hx([0; 32]))
        }),
        forged("a module hash", &|r| {
            r["modules"]["self"] = json!(hx([0; 32]))
        }),
        forged("an input", &|r| r["inputs"][1]["id"] = json!(hx([0; 32]))),
        json!({"what": "a pipeline receipt's signature", "stage": "signature", "expect": expect, "answer": cross}),
        resigned_signed("an unknown top-level field", &|r| r["extra"] = json!(1)),
        resigned_signed("version 3", &|r| r["version"] = json!(3)),
        held_to(
            "another job",
            json!({"app": "app-1", "job": "j8-3-0", "minVersion": 2}),
            answer,
        ),
        held_to(
            "another app",
            json!({"app": "app-2", "job": "j7-3-0", "minVersion": 2}),
            answer,
        ),
        held_to(
            "version 1 held to version 2",
            json!({"app": "app-1", "job": "j7-3-0", "minVersion": 2}),
            &v1,
        ),
        resigned("a tick with another tick's index", &|r| {
            r["runs"][0]["index"] = json!(7)
        }),
        resigned("a step with another step's index", &|r| {
            r["runs"][1]["index"] = json!(1)
        }),
        resigned("a tick that names a step", &|r| {
            r["runs"][0]["step"] = json!("load")
        }),
        resigned("runs out of order", &|r| {
            r["runs"].as_array_mut().unwrap().swap(2, 3)
        }),
        resigned_signed("a receipt of another job", &|r| r["job"] = json!("j8-3-0")),
        resigned("usage the job did not sign", &|r| {
            r["runs"][1]["usage"]["fuel"] = json!("3501")
        }),
        resigned("an output the job did not sign", &|r| {
            r["runs"][1]["outputs"][0]["size"] = json!(2049)
        }),
        resigned("a leader-ended run that names usage", &|r| {
            r["runs"][2]["usage"]["fuel"] = json!("5")
        }),
        resigned("a job key on two nodes", &|r| {
            r["runs"][3]["node"] = json!(9)
        }),
        resigned("a run without its evidence", &|r| {
            r["runs"][1].as_object_mut().unwrap().remove("job");
        }),
        json!({"what": "version 1", "stage": "runs", "expect": {"app": "app-1", "job": "j7-3-0", "minVersion": 1}, "answer": v1}),
        resigned("a module the receipt does not pin", &|r| {
            let a = job_assignment([0x99; 32], step_assignment().inputs);
            r["runs"][1] = job_proof("j7-3-0:s0.0", "load", 0, 0x41, 4, "s00", &a);
        }),
        resigned("a swapped input", &|r| {
            let inputs = vec![file_ref(0x77, 7, 4), output_file("t0")];
            let a = job_assignment([0xef; 32], inputs);
            r["runs"][1] = job_proof("j7-3-0:s0.0", "load", 0, 0x41, 4, "s00", &a);
        }),
        resigned("a later run's output read as an input", &|r| {
            let a = job_assignment([0x12; 32], vec![output_file("s00")]);
            r["runs"][0] = job_proof("j7-3-0:t0", "", 0, 0x41, 4, "t0", &a);
        }),
        resigned(
            "assignment evidence that does not hash to the signed digest",
            &|r| {
                r["runs"][1]["job"]["assignment"]["method"] = json!("other");
            },
        ),
        resigned("assignment evidence with another input size", &|r| {
            r["runs"][3]["job"]["assignment"]["inputs"][0]["size"] = json!(65);
        }),
        resigned("a caller spelled in capitals", &|r| {
            let caller = r["runs"][1]["job"]["assignment"]["caller"]
                .as_str()
                .unwrap();
            r["runs"][1]["job"]["assignment"]["caller"] = json!(caller.to_uppercase());
        }),
        resigned("a run without its assignment", &|r| {
            r["runs"][1]["job"]
                .as_object_mut()
                .unwrap()
                .remove("assignment");
        }),
        resigned("a step run as another pinned module", &|r| {
            r["runs"][1]["job"]["reference"] = json!("run");
        }),
        resigned("a step run as another method", &|r| {
            r["runs"][1]["job"]["reference"] = json!("com.test.load@2.0.0:other");
        }),
        resigned("a step run without the method it was started as", &|r| {
            r["runs"][1]["job"]
                .as_object_mut()
                .unwrap()
                .remove("reference");
        }),
        resigned("a run of another caller than the submitter", &|r| {
            r["submitter"] = json!(hx([5, 0, 0, 0, 3, 0xab, 0xcd, 0xee]));
        }),
        resigned("a run of another owner than the receipt names", &|r| {
            r["owner"] = json!("someone-else");
        }),
        resigned("a fuel budget with a leading zero", &|r| {
            r["runs"][1]["job"]["assignment"]["fuel"] = json!("05000000");
        }),
        resigned("a clock with a leading zero", &|r| {
            r["runs"][1]["job"]["assignment"]["startTsMs"] = json!("01700000000000");
        }),
        resigned("usage with a leading zero", &|r| {
            r["runs"][1]["usage"]["cpuMicros"] = json!("01500");
        }),
        resigned_signed("a step whose evidence reference is null", &|r| {
            r["runs"][1]["job"]["reference"] = Value::Null;
        }),
        job_run_refusal_of_owner_in_kelvin(&expect),
        resigned("a file of 2^60 bytes read as an input", &|r| {
            let a = job_assignment([0xef; 32], vec![file_ref(3, 1 << 60, 4), output_file("t0")]);
            r["runs"][1] = job_proof("j7-3-0:s0.0", "load", 0, 0x41, 4, "s00", &a);
            r["inputs"][0]["size"] = json!(1u64 << 60);
        }),
        resigned("an empty method run as an empty reference", &|r| {
            let mut a = tick0_assignment();
            a.method = String::new();
            r["runs"][0] = job_proof("j7-3-0:t0", "", 0, 0x41, 4, "t0", &a);
            r["runs"][0]["job"]["reference"] = json!("");
        }),
        resigned(
            "a reference with no package, an empty method and a module named empty",
            &|r| {
                let mut a = tick0_assignment();
                a.method = String::new();
                r["runs"][0] = job_proof("j7-3-0:t0", "", 0, 0x41, 4, "t0", &a);
                r["runs"][0]["job"]["reference"] = json!("x:");
                r["modules"][""] = json!(hx([0x12; 32]));
            },
        ),
        resigned("a module named empty", &|r| {
            r["modules"][""] = json!(hx([0x12; 32]));
        }),
        spelled("t00"),
        spelled("t+1"),
        spelled("s0.01"),
        spelled("t0\n"),
        spelled("t4294967296"),
    ];
    for r in &mut refused {
        let what = r["what"].as_str().unwrap_or_default().to_owned();
        if let Some((_, fragment)) = ERROR_FRAGMENTS.iter().find(|(w, _)| what.starts_with(w)) {
            r["error"] = json!(fragment);
        }
    }
    refused
}

/// A refusal's wording that mero-js, mero-kotlin and mero-swift share, by the start of its `what`.
const ERROR_FRAGMENTS: &[(&str, &str)] = &[
    ("the end state", "not signed by that key"),
    ("the release", "not signed by that key"),
    ("a delivered file", "not signed by that key"),
    ("a module hash", "not signed by that key"),
    ("an input", "not signed by that key"),
    ("a pipeline receipt's signature", "not signed by that key"),
    ("an unknown top-level field", "is not a known field"),
    ("version 3", "is not a job receipt version"),
    ("another job", "not job"),
    ("another app", "not job"),
    ("a receipt of another job", "not job"),
    ("version 1 held", "below the"),
    ("a tick with", "wrong step or index"),
    ("a step with", "wrong step or index"),
    ("a tick that names", "wrong step or index"),
    ("runs out of order", "out of start order or twice"),
    ("a run id spelled", "is no run of job"),
    (
        "usage the job did not sign",
        "is not that of what the proof says",
    ),
    (
        "an output the job did not sign",
        "is not that of what the proof says",
    ),
    ("a leader-ended run", "by the leader, yet names a report"),
    ("a job key on two nodes", "is named on two nodes"),
    ("a run without its evidence", "has no job evidence"),
    (
        "a module the receipt",
        "did not run the method and module it was started as",
    ),
    (
        "a step run as another",
        "did not run the method and module it was started as",
    ),
    (
        "a step run without the method",
        "did not run the method and module it was started as",
    ),
    (
        "a run of another",
        "ran for a caller or owner the job does not name",
    ),
    ("a fuel budget with", "is not a decimal integer"),
    ("a clock with", "is not a decimal integer"),
    ("usage with a leading", "is not a decimal integer"),
    ("a swapped input", "which is no input of the job"),
    ("a later run's output", "which is no input of the job"),
    (
        "assignment evidence",
        "does not hash to the digest the job signed",
    ),
    ("a caller spelled", "the caller is not lowercase hex"),
    ("a run without its assignment", "has no assignment evidence"),
    ("version 1", "only version 2"),
    (
        "an owner spelled",
        "ran for a caller or owner the job does not name",
    ),
    (
        "a file of 2^60",
        "does not hash to the digest the job signed",
    ),
    (
        "an empty method",
        "did not run the method and module it was started as",
    ),
    (
        "a reference with no package",
        "did not run the method and module it was started as",
    ),
    ("a module named empty", "pins a module named empty"),
];

/// What the accepted job receipt is held to.
fn job_run_expect() -> Value {
    json!({"app": "app-1", "job": "j7-3-0", "minVersion": 2})
}

/// The edits that turn `base` into `new`: `[pointer, value]` sets and `[pointer]` removals, so a
/// refused answer is stored as its base and what differs.
fn diff_ops(base: &Value, new: &Value, at: &str, out: &mut Vec<Value>) {
    match (base, new) {
        (Value::Object(b), Value::Object(n)) => {
            for k in b.keys().filter(|k| !n.contains_key(*k)) {
                out.push(json!([format!("{at}/{k}")]));
            }
            for (k, v) in n {
                assert!(!k.contains(['/', '~']), "{k} needs a pointer escape");
                match b.get(k) {
                    Some(old) => diff_ops(old, v, &format!("{at}/{k}"), out),
                    None => out.push(json!([format!("{at}/{k}"), v])),
                }
            }
        }
        (Value::Array(b), Value::Array(n)) if b.len() == n.len() => {
            for (i, (old, v)) in b.iter().zip(n).enumerate() {
                diff_ops(old, v, &format!("{at}/{i}"), out);
            }
        }
        _ if base != new => out.push(json!([at, new])),
        _ => {}
    }
}

/// `base` with `ops` applied: the inverse of [`diff_ops`].
fn apply_ops(base: &Value, ops: &[Value]) -> Value {
    let mut out = base.clone();
    for op in ops {
        let path = op[0].as_str().unwrap();
        let (parent, last) = path.rsplit_once('/').unwrap();
        let holder = if parent.is_empty() {
            &mut out
        } else {
            out.pointer_mut(parent).unwrap()
        };
        match (holder, op.get(1)) {
            (Value::Object(m), Some(v)) => {
                let _old = m.insert(last.to_owned(), v.clone());
            }
            (Value::Object(m), None) => {
                let _old = m.remove(last);
            }
            (Value::Array(a), Some(v)) => a[last.parse::<usize>().unwrap()] = v.clone(),
            _ => panic!("cannot apply {op}"),
        }
    }
    out
}

/// A refused case without its answer: what differs from the accepted answer, and what its
/// caller expects when that is not what the accepted one does.
fn compact_refusal(full: &Value, base: &Value, expect: &Value) -> Value {
    let mut ops = Vec::new();
    diff_ops(base, &full["answer"], "", &mut ops);
    assert_eq!(apply_ops(base, &ops), full["answer"], "{}", full["what"]);
    let mut out = json!({"what": full["what"], "stage": full["stage"], "ops": ops});
    for k in ["error"] {
        if let Some(v) = full.get(k) {
            out[k] = v.clone();
        }
    }
    if &full["expect"] != expect {
        out["expect"] = full["expect"].clone();
    }
    out
}

/// The vectors as one line per vector: objects two levels deep and the lists of vectors under
/// them are spread over lines, the rest is compact.
fn one_vector_per_line(value: &Value, depth: usize) -> String {
    let pad = "  ".repeat(depth + 1);
    let end = "  ".repeat(depth);
    match value {
        Value::Object(m) if depth < 2 => {
            let rows: Vec<String> = m
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{pad}{}: {}",
                        Value::from(k.as_str()),
                        one_vector_per_line(v, depth + 1)
                    )
                })
                .collect();
            format!("{{\n{}\n{end}}}", rows.join(",\n"))
        }
        Value::Array(a) if depth < 3 && a.len() > 1 => {
            let rows: Vec<String> = a.iter().map(|v| format!("{pad}{v}")).collect();
            format!("[\n{}\n{end}]", rows.join(",\n"))
        }
        _ => value.to_string(),
    }
}

async fn build() -> Value {
    let mock = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let node1 = public(NODE_1_SEED);
    let g2 = governances()[1].clone();

    let doc = receipt_doc(receipt_key_binding(&node1, &g2, CLUSTER, 1));
    let unbound = receipt_doc(unbound_binding(&node1, &g2));
    verify_receipt_key(&doc, &NONCE, CLUSTER, 1, &mock)
        .await
        .unwrap();
    assert!(verify_receipt_key(&unbound, &NONCE, CLUSTER, 1, &mock)
        .await
        .is_err());

    let answer = sign(
        &v1_receipt(json!({
            "n": 3,
            "zeta": [true, null, "caf\u{e9}"],
            "alpha": {"b": "x\u{1f600}y", "a": 0},
        })),
        1,
        NODE_1_SEED,
    );
    verify_pipeline_receipt(&answer, &node1).unwrap();
    assert!(verify_pipeline_receipt(&answer, &public(NODE_2_SEED)).is_err());

    let float_text = answer_text(
        r#"{"a":0.1,"b":1e+21,"c":-0.0,"d":5e-324,"e":1.5,"f":1.7976931348623157e+308,"g":[1e-7,123456789.125,100.0,1e+22]}"#,
    );
    let big_text = answer_text(
        r#"{"a":9007199254740993,"b":5000000000000000000,"c":-9223372036854775808,"d":1e+19,"e":10000000000000000000,"f":18446744073709551615}"#,
    );
    for text in [&float_text, &big_text] {
        let a: ReceiptAnswer = serde_json::from_str(text).unwrap();
        verify_pipeline_receipt(&a, &node1).unwrap();
    }

    // A string with a lone surrogate is not text: Rust fails to parse it, so every SDK refuses it.
    let surrogate_text = answer_text(r#""\ufffd""#).replace("\\ufffd", "\\ud800");
    assert!(surrogate_text.contains("\\ud800"));
    assert!(serde_json::from_str::<ReceiptAnswer>(&surrogate_text).is_err());

    let surrogate_node_text = answer_text("0").replace("\"node\":1", "\"node\":\"\\ud800\"");
    assert!(surrogate_node_text.contains("\\ud800"));
    assert!(serde_json::from_str::<ReceiptAnswer>(&surrogate_node_text).is_err());

    let reports: Vec<Value> = reports().iter().map(Report::vector).collect();

    let receipt = job_receipt();
    let job_answer = sign(&receipt, 1, NODE_1_SEED);
    let parsed = verify_pipeline_receipt(&job_answer, &node1).unwrap();
    let keys = verify_job_reports(&parsed).unwrap();
    let job_key = hx(public(0x41));
    assert_eq!(keys.get(&job_key), Some(&4));
    assert_eq!(keys.len(), 1);
    let job_doc: &AttestationDoc = &parsed.job_attestations[&job_key];
    let (_, got) = verify_job_key(job_doc, &JOB_NONCE, &mock).await.unwrap();
    assert_eq!(hx(got), job_key);

    let run_receipt = job_run_receipt();
    let run_answer = sign_job(&run_receipt, 1, NODE_1_SEED);
    let expect = job_run_expect();
    let held = JobExpect {
        app: "app-1",
        job: "j7-3-0",
        min_version: 2,
    };
    let parsed = verify_signed_job_receipt(&run_answer, &node1, &held).unwrap();
    let keys = verify_job_runs(&parsed).unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys.get(&job_key), Some(&4));
    let run_doc = job_run_attestation(&parsed, CLUSTER, &job_key, 4).unwrap();
    verify_job_key(run_doc, &JOB_NONCE, &mock).await.unwrap();
    // The owner the job was submitted under is the receipt's, whoever owns the app by now.
    let handed_on = sign_job(&job_run_receipt_of("former-owner-account"), 1, NODE_1_SEED);
    let parsed = verify_signed_job_receipt(&handed_on, &node1, &held).unwrap();
    assert_eq!(parsed.owner, "former-owner-account");
    verify_job_runs(&parsed).unwrap();
    // A delivered file of 2^63 bytes and a creation time of 2^63 ms are u64s like any other:
    // every SDK reads them.
    let large_file = sign_job(
        &edited(&run_receipt, |r| {
            r["deliveries"][0]["file"]["size"] = json!(1u64 << 63);
            r["createdTsMs"] = json!(1u64 << 63);
        }),
        1,
        NODE_1_SEED,
    );
    let parsed = verify_signed_job_receipt(&large_file, &node1, &held).unwrap();
    verify_job_runs(&parsed).unwrap();
    let base = serde_json::to_value(&run_answer).unwrap();
    let refused: Vec<Value> = job_run_refusals(&run_receipt, &run_answer)
        .iter()
        .map(|full| compact_refusal(full, &base, &expect))
        .collect();
    for r in &refused {
        let held_to = r.get("expect").unwrap_or(&expect);
        let a: ReceiptAnswer =
            serde_json::from_value(apply_ops(&base, r["ops"].as_array().unwrap())).unwrap();
        let expect = JobExpect {
            app: held_to["app"].as_str().unwrap(),
            job: held_to["job"].as_str().unwrap(),
            min_version: held_to["minVersion"].as_u64().unwrap() as u32,
        };
        let held = verify_signed_job_receipt(&a, &node1, &expect);
        let signed = held.is_ok();
        assert!(
            held.and_then(|p| verify_job_runs(&p)).is_err(),
            "{}",
            r["what"]
        );
        assert_eq!(signed, r["stage"] == "runs", "{}", r["what"]);
    }

    json!({
        "bindings": bindings(),
        "nonce": hx(NONCE),
        "cluster": CLUSTER,
        "governance": g2,
        "nodes": {"1": hx(public(NODE_1_SEED)), "2": hx(public(NODE_2_SEED))},
        "mockDoc": doc,
        "unboundMockDoc": unbound,
        "receiptAnswer": answer,
        "floatAnswerText": float_text,
        "bigNumberAnswerText": big_text,
        "loneSurrogateAnswerText": surrogate_text,
        "loneSurrogateNodeAnswerText": surrogate_node_text,
        "reportMessages": reports,
        "assignmentMessages": assignment_messages(),
        "jobKeyBindings": job_binding_vectors(),
        "jobScratchBindings": job_scratch_vectors(),
        "jobReceipt": {
            "clusterIdentity": hx([0x21; 32]),
            "jobNonce": hx(JOB_NONCE),
            "answer": job_answer,
        },
        "jobRunReceipt": {
            "clusterIdentity": hx([0x21; 32]),
            "jobNonce": hx(JOB_NONCE),
            "expect": expect,
            "answer": run_answer,
            "handedOnAnswer": handed_on,
            "largeFileAnswer": large_file,
            "refused": refused,
        },
    })
}

#[tokio::test]
async fn the_committed_receipt_vectors_are_what_core_produces() {
    let mut text = one_vector_per_line(&build().await, 0);
    text.push('\n');
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/receipt-vectors.json");
    if std::env::var_os(UPDATE_VAR).is_some() {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == text,
        "{} differs from what core produces; run `{UPDATE_VAR}=1 cargo test -p calimero-client --test receipt_vectors`",
        path.display()
    );
}

#[test]
fn every_report_vector_is_what_report_message_returns() {
    for r in reports() {
        let v = r.vector();
        let bytes = r.message_bytes();
        assert_eq!(v["messageHex"], hx(&bytes));
        assert_eq!(v["sha256"], hx(Sha256::digest(&bytes)));
        assert_eq!(v["reason"].is_null(), r.reason.is_none());
    }
}
