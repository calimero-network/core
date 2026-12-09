//! What an ended job keeps for its receipt: the content ids of its files, the proof of each run
//! and the attestation of each job node, read only once the job and all its runs have ended.

use serde_json::json;

use super::job_ticks::{
    end_done, end_tick, file_mark, finishing, job, list_failing, ok, submitted, tick, T0,
};
use super::jobs::RELEASE;
use super::runs::{leader, World, INPUT};
use super::*;
use crate::component::job_receipts::{receipt_source_within, JobReceiptSource, Unready};
use crate::component::jobs::{JobPin, JobState};
use calimero_client::receipt::{
    job_receipt_message, verify_job_runs, verify_signed_job_receipt, JobExpect, ReceiptAnswer,
};
use ed25519_dalek::Signer;

fn source(w: &World, evidence: bool) -> Result<JobReceiptSource, Unready> {
    w.r.machine.job_receipt_source("j0-1-0", evidence)
}

/// The content id of the app file `key`, as its record spells it.
fn content_id(w: &World, key: &str) -> String {
    let blobs = &w.r.machine.state.component.blobs.records;
    let record = &blobs[&crate::component::parse_hex32(key).unwrap()];
    record.file.content_id().unwrap()
}

/// Job `j0-1-0`: tick 0 starts step `a` over file 4 and delivers it, the step ends done with file 5,
/// tick 1 finishes.
fn finished() -> World {
    let mut w = submitted(None);
    let f = file_mark(4);
    let list = vec![
        json!({ "start": { "step": "a", "method": "step", "inputs": [f.id] } }),
        json!({ "deliver": { "file": f.id, "name": "report.csv" } }),
        json!({ "deliver": { "file": f.id, "name": "caf\u{e9}.csv" } }),
    ];
    tick(&mut w, T0, list, vec![f]);
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", vec![file_mark(5)]);
    end_tick(&mut w, "j0-1-0:t1", &finishing(), Vec::new());
    w
}

/// Rewrites job `j0-1-0`'s state, as no entry could while a run of it is going.
fn set_state(w: &World, state: JobState) {
    let mut j = job(w);
    j.state = state;
    let _old = (w.r.machine.state.component.tables.jobs()).insert(j.id.clone(), j);
}

#[test]
fn an_ended_jobs_receipt_names_its_files_by_content_id_and_each_run_in_start_order() {
    let w = finished();
    let got = source(&w, true).unwrap();
    assert_eq!(
        (got.job.state, got.job.release.as_str()),
        (JobState::Finished, RELEASE)
    );
    let held = job(&w);
    assert_eq!(got.yaml.id, content_id(&w, &fid(INPUT)));
    assert_eq!(got.yaml.size, held.yaml.size);
    assert_eq!(got.inputs.len(), 1);
    assert_eq!(got.inputs[0].id, content_id(&w, &fid(2)));
    let delivered: Vec<(u32, &str, &str)> = (got.deliveries.iter())
        .map(|d| (d.index, d.name.as_str(), d.file.id.as_str()))
        .collect();
    let cid = file_mark(4).id;
    assert_eq!(
        delivered,
        [(0, "report.csv", &cid[..]), (1, "caf\u{e9}.csv", &cid[..])]
    );
    let runs: Vec<(&str, &str, &str)> = (got.runs.iter())
        .map(|p| (p.run.as_str(), p.step.as_str(), p.outcome.as_str()))
        .collect();
    assert_eq!(
        runs,
        [
            ("j0-1-0:t0", "", "done"),
            ("j0-1-0:s0.0", "a", "done"),
            ("j0-1-0:t1", "", "done")
        ]
    );
    assert!(got
        .runs
        .iter()
        .all(|p| p.signature.is_some() && p.job.is_some()));
    assert_eq!(got.runs[1].outputs.len(), 1, "what the step made");
    assert_eq!(got.attestations.len(), 1, "one job key ran every run");
    assert_eq!(got.pins, Vec::new());
}

#[test]
fn a_job_whose_receipt_would_pass_the_cap_has_none() {
    let w = finished();
    let tables = &w.r.machine.state.component.tables;
    let read = |runs, bytes| receipt_source_within(tables, "j0-1-0", true, runs, bytes);
    assert!(read(3, 1 << 20).is_ok());
    assert_eq!(read(2, 1 << 20), Err(Unready::TooLarge), "by runs");
    assert_eq!(read(3, 100), Err(Unready::TooLarge), "by bytes");
    assert_eq!(Unready::TooLarge.code(), "RECEIPT_TOO_LARGE");
}

#[test]
fn a_job_over_the_run_cap_is_refused_before_any_of_its_run_rows_are_read() {
    let w = submitted(None);
    let tables = &w.r.machine.state.component.tables;
    let before = tables.store().reads();
    let got = receipt_source_within(tables, "j0-1-0", true, 0, 1 << 20);
    assert_eq!(got, Err(Unready::TooLarge));
    assert!(tables.store().reads() - before <= 2, "the job row only");
}

#[test]
fn reading_proofs_stops_once_they_pass_the_byte_cap() {
    let w = finished();
    let tables = &w.r.machine.state.component.tables;
    let mut proof = source(&w, true).unwrap().runs[0].clone();
    proof.job.as_mut().unwrap().message = "x".repeat(100_000);
    for n in 0..100 {
        proof.run = format!("j0-1-0:t{n}");
        let _new = tables
            .job_receipt_proofs()
            .insert(("j0-1-0".to_owned(), proof.run.clone()), proof.clone());
    }
    let before = tables.store().reads();
    let got = receipt_source_within(tables, "j0-1-0", true, 1_000, 1 << 20);
    assert_eq!(got, Err(Unready::TooLarge));
    let read = tables.store().reads() - before;
    assert!(read < 40, "read {read} rows");
}

#[test]
fn a_receipt_without_evidence_leaves_out_what_each_job_signed_and_its_attestations() {
    let got = source(&finished(), false).unwrap();
    assert!(got
        .runs
        .iter()
        .all(|p| p.job.is_none() && p.signature.is_some()));
    assert!(got.attestations.is_empty());
}

#[test]
fn a_receipt_names_the_component_hash_of_the_app_and_of_each_package_the_job_pinned() {
    let mut got = source(&finished(), true).unwrap();
    got.job.compute_bundle = Some("12".repeat(32));
    let pin = |package: &str, refused: bool, compute: &str| JobPin {
        package: package.into(),
        version: "2.0.0".into(),
        refused,
        compute: compute.into(),
        methods: BTreeMap::new(),
    };
    got.pins = vec![
        pin("com.test.load", false, &"ef".repeat(32)),
        pin("com.test.bad", true, ""),
    ];
    let r = crate::api::job_receipt::build_job_receipt(2, &"ab".repeat(32), "app", &got);
    assert_eq!(
        r.modules,
        BTreeMap::from([
            ("self".to_owned(), "12".repeat(32)),
            ("com.test.load@2.0.0".to_owned(), "ef".repeat(32)),
        ]),
        "a refused pin ran nothing"
    );
}

#[test]
fn a_job_has_no_receipt_while_it_or_any_run_of_it_is_running() {
    let mut w = submitted(None);
    assert_eq!(
        w.r.machine.job_receipt_source("nope", true),
        Err(Unready::NoSuchJob)
    );
    assert_eq!(
        source(&w, true),
        Err(Unready::NotEnded),
        "its tick is running"
    );
    let list = vec![json!({ "start": { "step": "a", "method": "step" } })];
    tick(&mut w, T0, list, Vec::new());
    assert_eq!(
        source(&w, true),
        Err(Unready::NotEnded),
        "its step is running"
    );
    // The job fails while its step still runs: it has no receipt until the step ends too.
    set_state(&w, JobState::Failed);
    assert_eq!(
        source(&w, true),
        Err(Unready::NotEnded),
        "its step still runs"
    );
    let _done = end_done(&mut w, "j0-1-0:s0.0", b"\"ok\"", Vec::new());
    assert!(source(&w, true).is_ok());
    set_state(&w, JobState::Running);
    assert_eq!(
        source(&w, true),
        Err(Unready::NotEnded),
        "recorded running, no run going"
    );
}

#[test]
fn a_job_the_runner_failed_states_its_reason_and_a_run_the_leader_ended_has_no_report() {
    let mut w = submitted(None);
    tick(
        &mut w,
        T0,
        vec![json!({ "fail": { "reason": "bad input" } })],
        Vec::new(),
    );
    let got = source(&w, true).unwrap();
    assert_eq!(
        (got.job.state, got.job.reason.as_deref()),
        (JobState::Failed, Some("bad input"))
    );

    let mut w = submitted(None);
    let list = vec![json!({ "start": { "step": "a", "method": "step" } })];
    tick(&mut w, T0, list, Vec::new());
    let refused = FinalOutcome::Failed {
        reason: FailedReason::Refused,
    };
    let entry = leader(&w, "j0-1-0:s0.0", refused);
    ok(&mut w, entry);
    end_tick(&mut w, "j0-1-0:t1", &finishing(), Vec::new());
    let step = &source(&w, true).unwrap().runs[1];
    assert_eq!(step.outcome, "failed:refused");
    assert_eq!((step.signature.as_ref(), step.job.as_ref()), (None, None));
    assert_eq!(step.node, None, "it was never assigned");
}

#[test]
fn a_job_whose_kept_yaml_or_deliveries_are_missing_has_none() {
    use calimero_collections::encoding::key::KeyPart;
    for (what, kind, index) in [("yaml", 0, 0), ("a delivery", 2, 1)] {
        let w = finished();
        let mut files = w.r.machine.state.component.tables.job_receipt_files();
        assert!(
            files.remove(&("j0-1-0".to_owned(), kind, index)).is_some(),
            "{what} was kept"
        );
        assert_eq!(source(&w, true), Err(Unready::NoRecord), "{what}");
    }
    let w = finished();
    let files = w.r.machine.state.component.tables.job_receipt_files();
    assert_eq!(files.under(&[KeyPart::Str("j0-1-0".into())]).len(), 4);
}

/// The receipt of job `j0-1-0` as the node builds it and a node's receipt key signs it, version 2.
fn signed(w: &World, key: &ed25519_dalek::SigningKey) -> ReceiptAnswer {
    let got = source(w, true).unwrap();
    let cluster = hex::encode([0xab; 32]);
    let receipt = crate::api::job_receipt::build_job_receipt(2, &cluster, "app", &got);
    let receipt = serde_json::to_value(&receipt).unwrap();
    ReceiptAnswer {
        signature: hex::encode(key.sign(&job_receipt_message(&receipt)).to_bytes()),
        receipt,
        node: 1,
    }
}

#[test]
fn the_receipt_the_node_builds_verifies_offline_under_the_clients_checks() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    let verify = |w: &World| {
        let expect = JobExpect {
            app: "app",
            job: "j0-1-0",
            min_version: 2,
        };
        verify_signed_job_receipt(&signed(w, &key), &key.verifying_key().to_bytes(), &expect)
            .unwrap()
    };
    let w = finished();
    let receipt = verify(&w);
    let keys = verify_job_runs(&receipt).unwrap();
    assert_eq!(keys.len(), 1, "one job key signed every run: {keys:?}");
    assert_eq!(receipt.runs.len(), 3);
    assert_eq!(
        (receipt.job.as_str(), receipt.state.as_str()),
        ("j0-1-0", "finished")
    );
    assert_eq!(receipt.deliveries.len(), 2);
    assert_eq!(receipt.usage.fuel, job(&w).budget.used.fuel.to_string());

    let mut w = submitted(None);
    let failed = list_failing(&mut w, T0, "the input was empty");
    ok(&mut w, failed);
    let receipt = verify(&w);
    verify_job_runs(&receipt).unwrap();
    assert_eq!(receipt.state, "failed");
    assert_eq!(
        receipt.runs[0].job.as_ref().unwrap().message,
        "the input was empty"
    );
}

#[test]
fn a_receipt_lists_the_steps_a_fail_fast_failure_cancelled() {
    let mut w = submitted(None);
    let step = |name: &str| json!({ "start": { "step": name, "method": "step", "failFast": "g" } });
    tick(&mut w, T0, vec![step("a"), step("b")], vec![]);
    let failed = list_failing(&mut w, "j0-1-0:s0.0", "");
    ok(&mut w, failed);
    assert!(
        w.r.machine
            .run_record("j0-1-0:s0.1")
            .unwrap()
            .cancel_requested
    );
    let stopped = leader(&w, "j0-1-0:s0.1", FinalOutcome::Cancelled);
    ok(&mut w, stopped);
    end_tick(&mut w, "j0-1-0:t1", &finishing(), vec![]);
    let got = source(&w, false).unwrap();
    let outcome = |step: &str| {
        got.runs
            .iter()
            .find(|r| r.step == step)
            .expect("listed")
            .outcome
            .clone()
    };
    assert_eq!(outcome("b"), "cancelled");
    assert!(outcome("a").starts_with("failed"));
}
