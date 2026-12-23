//! How a replica applies the compute run entries: every rule is a no-op or a state change
//! judged on the record, the entry and the app's blobs alone.

use ed25519_dalek::SigningKey;
use std::sync::Arc;

use super::*;
use crate::job_wire::{
    assignment_digest, sign_report, Assignment, FailReason, OutputRef, Report, ReportStatus,
    ReportUsage, RunBudget, RunInput, MAX_RUN_LOG_BYTES,
};

pub(super) const DIGEST: [u8; 32] = [9; 32];
/// The sealed file every started run names, held from the start of a `World`.
pub(super) const INPUT: u8 = 0xab;

type Edit = (&'static str, fn(&mut Report));
type Refusal = (&'static str, &'static str, fn(&mut FinalEntry));

/// A machine and the index its next entry gets.
pub(super) struct World {
    pub(super) r: Rig,
    pub(super) last: u64,
}

impl World {
    pub(super) fn new() -> Self {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _f = r.apply(2, &file_by(INPUT, 0, None, Some("a")));
        Self { r, last: 2 }
    }

    pub(super) fn push(&mut self, cmd: &ComponentCmd) -> Applied {
        self.last += 1;
        self.r
            .apply(self.last, &crate::component::encode_entry(cmd))
    }

    pub(super) fn push_bytes(&mut self, bytes: &[u8]) -> Applied {
        self.last += 1;
        self.r.apply(self.last, bytes)
    }

    pub(super) fn record(&self, run: &str) -> RunRecord {
        self.r.machine.run_record(run).expect("no record")
    }

    fn state(&self, run: &str) -> RunState {
        self.record(run).state
    }

    pub(super) fn active(&self) -> Vec<String> {
        self.r.machine.active_runs()
    }

    /// A call that starts `starts` and cancels `cancels`.
    pub(super) fn call(&mut self, starts: Vec<ComputeStart>, cancels: &[&str]) -> Applied {
        let mut cmd: ComponentCmd =
            crate::component::decode_entry(&super::call(self.last, None, Vec::new())).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.outcome.compute_starts = starts;
            c.outcome.compute_cancels = cancels.iter().map(|c| (*c).to_owned()).collect();
        }
        self.push(&cmd)
    }

    pub(super) fn start(&mut self, run: &str) {
        let a = self.call(vec![started(run)], &[]);
        assert!(!a.conflict, "{a:?}");
    }

    /// The next attempt of `run`, assigned to the job key of `signer`.
    pub(super) fn assign(&mut self, run: &str, signer: &SigningKey) -> Applied {
        let n = u32::try_from(self.record(run).attempts.len()).unwrap() + 1;
        self.push(&attempt(run, n, signer, DIGEST))
    }

    /// The next attempt of `run`, committing the digest a leader computes for the assignment it
    /// builds from the run's record and blobs, as `build_assignment` does; answers it.
    pub(super) fn assign_as_leader(
        &mut self,
        run: &str,
        signer: &SigningKey,
    ) -> (Applied, [u8; 32]) {
        let rec = self.record(run);
        let n = u32::try_from(rec.attempts.len()).unwrap() + 1;
        let blobs = &self.r.machine.state.component.blobs.records;
        let inputs = (rec.inputs.iter())
            .map(|i| {
                let file = &blobs[&crate::component::parse_hex32(&i.id).unwrap()].file;
                RunInput {
                    id: file.content_id().unwrap(),
                    size: i.size,
                    sha256: i.sha256.clone(),
                    segments: file.segments.clone(),
                }
            })
            .collect();
        let assignment = Assignment {
            app: self.r.machine.app_id.to_string(),
            run: run.to_owned(),
            attempt: n,
            method: rec.method.clone(),
            args: rec.args.0.clone(),
            bundle: rec
                .compute_bundle
                .clone()
                .unwrap_or_else(|| "00".repeat(32)),
            caller: rec.caller.clone(),
            owner: "bob".to_owned(),
            start_ts_ms: rec.start_ts_ms,
            budget: RunBudget {
                fuel: rec.caps.fuel,
                memory_mib: rec.caps.memory_mib,
                wall_secs: rec.caps.wall_secs,
            },
            inputs,
            seed: vec![1, 2, 3],
            token: "ab".repeat(32),
            signature: String::new(),
        };
        let digest = assignment_digest(&assignment).unwrap();
        (self.push(&attempt(run, n, signer, digest)), digest)
    }

    /// A valid job final of `run`'s latest attempt, to edit.
    pub(super) fn done(&self, run: &str, signer: &SigningKey) -> FinalEntry {
        let n = u32::try_from(self.record(run).attempts.len()).unwrap();
        let outputs = vec![out(1)];
        let report = report(run, n, ReportStatus::Done, None, &outputs);
        FinalEntry {
            run: run.into(),
            attempt: n,
            outcome: FinalOutcome::Done,
            signature: Some(sign_report(signer, &DIGEST, &report).unwrap()),
            report: Some(report),
            outputs,
            log: None,
            usage: usage(),
            result: Outcome {
                diff: vec![w("result", run)],
                ..Outcome::default()
            },
            base_index: self.last,
            ts_ms: 9,
            id_term: 1,
            id_seq: 7,
            origins: Default::default(),
            pins: Vec::new(),
            charged: 0,
        }
    }

    pub(super) fn finish(&mut self, entry: FinalEntry) -> Applied {
        self.push(&ComponentCmd::ComputeFinal(Box::new(entry)))
    }

    /// The blobs held besides the shared input.
    fn files(&self) -> Vec<String> {
        let mut held = held(&self.r);
        held.retain(|id| id != &fid(INPUT));
        held
    }

    fn wrote(&self, key: &str) -> Option<Vec<u8>> {
        self.r.machine.view().get(&stored_key(key))
    }
}

fn stored_key(key: &str) -> Vec<u8> {
    key.as_bytes().to_vec()
}

pub(super) fn job_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

pub(super) fn started(run: &str) -> ComputeStart {
    ComputeStart {
        run: run.into(),
        method: "digest".into(),
        args: Bytes(b"{\"n\":1}".to_vec()),
        inputs: vec![RunInputRef {
            id: fid(INPUT),
            size: 5,
            sha256: "cd".repeat(32),
        }],
        caps: RunCaps {
            fuel: 5,
            memory_mib: 64,
            wall_secs: 7,
        },
        result_method: "onDone".into(),
        owner: "alice".into(),
    }
}

fn attempt(run: &str, n: u32, signer: &SigningKey, digest: [u8; 32]) -> ComponentCmd {
    ComponentCmd::ComputeAttempt(Box::new(AttemptEntry {
        run: run.into(),
        attempt: n,
        node: u64::from(n) + 40,
        job_key: hex::encode(signer.verifying_key().to_bytes()),
        assignment_digest: hex::encode(digest),
        ts_ms: 100 + u64::from(n),
        job_attestation: Some(job_doc(signer, u64::from(n) + 40)),
        owner: "bob".into(),
    }))
}

#[test]
fn an_attempts_assignment_names_the_owner_its_entry_recorded() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let a = w.push(&attempt("r1", 1, &k, DIGEST));
    assert!(!a.conflict, "{a:?}");
    let rec = w.r.machine.run_record("r1").unwrap();
    assert_eq!(rec.owner, "alice", "the owner when the run started");
    assert_eq!(rec.attempt(1).unwrap().owner, "bob");
    assert_eq!(
        rec.owner_of(1, "carol"),
        "bob",
        "a new leader builds the same bytes"
    );
    assert_eq!(
        rec.owner_of(2, "carol"),
        "carol",
        "the next attempt reads it again"
    );
    w.start("r2");
    let ComponentCmd::ComputeAttempt(mut before) = attempt("r2", 1, &k, DIGEST) else {
        unreachable!()
    };
    before.owner.clear();
    let a = w.push(&ComponentCmd::ComputeAttempt(before));
    assert!(!a.conflict, "{a:?}");
    let rec = w.r.machine.run_record("r2").unwrap();
    assert_eq!(
        rec.owner_of(1, "carol"),
        "alice",
        "an entry from before names none"
    );
}

/// A job node's attestation of `signer`'s key, as a leader would record it.
pub(super) fn job_doc(signer: &SigningKey, node: u64) -> crate::attest::AttestationDoc {
    crate::attest::AttestationDoc {
        quote: String::new(),
        transport_key: "00".repeat(32),
        app_hash: "00".repeat(32),
        nonce: "01".repeat(32),
        release: crate::attest::Release {
            version: "1.0.0".into(),
            profile: "mock".into(),
        },
        cluster: "test".into(),
        node,
        mock: true,
        receipt_key: None,
        governance: None,
        kms: None,
        job_key: Some(hex::encode(signer.verifying_key().to_bytes())),
        cluster_identity: Some("cc".repeat(32)),
        slots: None,
        interval: None,
        scratch: None,
    }
}

#[test]
fn an_attempt_from_before_attestations_decodes_and_unknown_fields_are_ignored() {
    let entry: AttemptEntry = serde_json::from_value(serde_json::json!({
        "run": "r1", "attempt": 1, "node": 4, "jobKey": "aa", "assignmentDigest": "bb", "tsMs": 1,
    }))
    .unwrap();
    assert!(entry.job_attestation.is_none());
    // No field is refused, as on every release since compute runs: so a release before this one
    // decodes this release's entries too.
    let _later: AttemptEntry = serde_json::from_value(serde_json::json!({
        "run": "r1", "attempt": 1, "node": 4, "jobKey": "aa", "assignmentDigest": "bb", "tsMs": 1,
        "somethingLater": true,
    }))
    .unwrap();
}

/// A file the run wrote: ids and hashes are hashes, as a report spells them.
pub(super) fn out(n: u8) -> FileMark {
    FileMark::fixture(n, 10 + u64::from(n))
}

fn usage() -> ReportUsage {
    ReportUsage {
        cpu_micros: 5,
        gib_micros: 6,
        fuel: 5,
    }
}

pub(super) fn report(
    run: &str,
    attempt: u32,
    status: ReportStatus,
    reason: Option<FailReason>,
    outputs: &[FileMark],
) -> Report {
    Report {
        app: "app".into(),
        run: run.into(),
        attempt,
        status,
        reason,
        message: String::new(),
        result: if status == ReportStatus::Done {
            b"\"ok\"".to_vec()
        } else {
            Vec::new()
        },
        outputs: outputs
            .iter()
            .map(|o| OutputRef {
                id: o.id.clone(),
                size: o.size,
                sha256: hex::encode(&o.sha256.0),
                segments: o.segments.clone(),
            })
            .collect(),
        log: None,
        usage: usage(),
    }
}

/// A leader outcome of the latest attempt, with no usage.
pub(super) fn leader(w: &World, run: &str, outcome: FinalOutcome) -> FinalEntry {
    FinalEntry {
        outcome,
        report: None,
        signature: None,
        outputs: Vec::new(),
        usage: ReportUsage::default(),
        ..w.done(run, &job_key(1))
    }
}

/// The reason a permanent refusal answered: nothing changed and it is not a conflict.
pub(super) fn why(a: &Applied) -> String {
    assert!(!a.conflict, "a conflict, not a refusal: {a:?}");
    assert_eq!(a.status, Status::AppError, "{a:?}");
    a.error.as_str().expect("no reason").to_owned()
}

#[test]
fn a_started_run_is_a_queued_record_and_an_active_id() {
    let mut w = World::new();
    w.start("r1");
    let rec = w.record("r1");
    assert_eq!(rec.state, RunState::Queued);
    assert_eq!(
        (
            rec.method.as_str(),
            rec.result_method.as_str(),
            rec.bundle.as_str()
        ),
        ("digest", "onDone", "b")
    );
    assert_eq!(
        rec.args_hash,
        hex::encode(calimero_identity::sha256(b"{\"n\":1}"))
    );
    assert_eq!(rec.args.0, b"{\"n\":1}");
    assert_eq!(rec.owner, "alice");
    assert_eq!(
        rec.caller,
        Caller::Account {
            account: "a".into()
        }
    );
    assert_eq!(rec.start_ts_ms, 1);
    assert_eq!(rec.inputs[0].size, 5);
    assert_eq!(rec.caps.fuel, 5);
    assert!(!rec.cancel_requested && rec.attempts.is_empty() && rec.final_.is_none());
    assert_eq!(w.active(), ["r1"]);
}

#[test]
fn a_run_starts_on_the_bundle_that_ran_it_whatever_is_installed_later() {
    let mut w = World::new();
    w.start("r1");
    let upgrade = ComponentCmd::Upgrade {
        bundle: "b2".into(),
        compute_bundle: None,
        job_delivery: None,
        base_index: w.last,
    };
    let _a = w.push(&upgrade);
    w.start("r2");
    assert_eq!(
        (
            w.record("r1").bundle.as_str(),
            w.record("r2").bundle.as_str()
        ),
        ("b", "b2")
    );
}

#[test]
fn a_run_pins_the_compute_component_the_groups_bundle_shipped_with() {
    let mut w = World::new();
    let upgrade = |w: &World, bundle: &str, compute: Option<&str>| ComponentCmd::Upgrade {
        bundle: bundle.into(),
        compute_bundle: compute.map(str::to_owned),
        job_delivery: None,
        base_index: w.last,
    };
    w.start("r1");
    let a = w.push(&upgrade(&w, "b2", Some("c2")));
    assert!(!a.conflict, "{a:?}");
    w.start("r2");
    let a = w.push(&upgrade(&w, "b3", Some("c3")));
    assert!(!a.conflict, "{a:?}");
    w.start("r3");
    let _a = w.push(&upgrade(&w, "b4", None));
    w.start("r4");
    let pinned = |run: &str| w.record(run).compute_bundle;
    assert_eq!(pinned("r1"), None, "init named none");
    assert_eq!(pinned("r2").as_deref(), Some("c2"));
    assert_eq!(pinned("r3").as_deref(), Some("c3"));
    assert_eq!(pinned("r4"), None, "the release without one");
}

#[test]
fn a_run_started_by_a_call_that_did_not_end_ok_is_not_recorded() {
    let mut w = World::new();
    let mut cmd: ComponentCmd =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap();
    if let ComponentCmd::Call(c) = &mut cmd {
        c.outcome.status = Status::AppError;
        c.outcome.compute_starts = vec![started("r1")];
    }
    let _a = w.push(&cmd);
    assert!(w.active().is_empty() && w.r.machine.run_record("r1").is_none());
}

#[test]
fn a_start_past_the_active_cap_or_of_a_known_id_is_dropped() {
    let mut w = World::new();
    let all: Vec<_> = (0..=host::MAX_ACTIVE_RUNS)
        .map(|i| started(&format!("r{i:02}")))
        .collect();
    let _a = w.call(all, &[]);
    assert_eq!(w.active().len(), host::MAX_ACTIVE_RUNS);
    assert!(w
        .r
        .machine
        .run_record(&format!("r{:02}", host::MAX_ACTIVE_RUNS))
        .is_none());
    // A known id keeps its record.
    let _a = w.push(&attempt("r00", 1, &job_key(1), DIGEST));
    let mut again = started("r00");
    again.method = "other".into();
    let _a = w.call(vec![again], &[]);
    assert_eq!(w.record("r00").method, "digest");
    assert_eq!(w.state("r00"), RunState::Running);
}

#[test]
fn a_cancel_flags_an_active_run_and_nothing_else() {
    let mut w = World::new();
    w.start("r1");
    w.start("r2");
    let _a = w.call(Vec::new(), &["r1", "nobody"]);
    assert!(w.record("r1").cancel_requested);
    assert!(!w.record("r2").cancel_requested);
    assert!(w.r.machine.run_record("nobody").is_none());
    // A finished run is not cancelled after the fact.
    let _a = w.assign("r2", &job_key(1));
    let done = w.done("r2", &job_key(1));
    assert!(!w.finish(done).conflict);
    let _a = w.call(Vec::new(), &["r2"]);
    assert!(!w.record("r2").cancel_requested);
}

#[test]
fn attempts_are_numbered_from_one_in_order_up_to_three() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    assert_eq!(
        why(&w.push(&attempt("r1", 2, &k, DIGEST))),
        "attempt is not the next one"
    );
    assert_eq!(
        why(&w.push(&attempt("r1", 0, &k, DIGEST))),
        "attempt is not the next one"
    );
    assert!(!w.assign("r1", &k).conflict);
    assert_eq!(w.state("r1"), RunState::Running);
    assert_eq!(
        why(&w.push(&attempt("r1", 1, &k, DIGEST))),
        "attempt is not the next one"
    );
    assert!(!w.assign("r1", &job_key(2)).conflict);
    assert!(!w.assign("r1", &job_key(3)).conflict);
    assert_eq!(
        why(&w.push(&attempt("r1", 4, &k, DIGEST))),
        "no attempts left"
    );
    let rec = w.record("r1");
    assert!(rec.attempt(0).is_none(), "attempts count from 1");
    assert_eq!(rec.attempt(2).map(|a| a.node), Some(42));
    assert!(rec.attempt(4).is_none());
    let nodes: Vec<_> = rec
        .attempts
        .iter()
        .map(|a| (a.attempt, a.node, a.ts_ms))
        .collect();
    assert_eq!(nodes, [(1, 41, 101), (2, 42, 102), (3, 43, 103)]);
    assert_eq!(
        rec.attempts[1].job_key,
        hex::encode(job_key(2).verifying_key().to_bytes())
    );
    assert_eq!(rec.attempts[0].assignment_digest, hex::encode(DIGEST));
}

#[test]
fn an_attempt_needs_an_active_run_without_a_cancel_and_hash_spelled_keys() {
    let mut w = World::new();
    let k = job_key(1);
    assert_eq!(
        why(&w.push(&attempt("nobody", 1, &k, DIGEST))),
        "run is not active"
    );
    w.start("r1");
    for (job_key, digest) in [
        ("zz".repeat(32), hex::encode(DIGEST)),
        (
            hex::encode(k.verifying_key().to_bytes()).to_uppercase(),
            hex::encode(DIGEST),
        ),
        (hex::encode(k.verifying_key().to_bytes()), "ab".repeat(31)),
    ] {
        let bad = ComponentCmd::ComputeAttempt(Box::new(AttemptEntry {
            run: "r1".into(),
            attempt: 1,
            node: 1,
            job_key,
            assignment_digest: digest,
            ts_ms: 1,
            job_attestation: None,
            owner: String::new(),
        }));
        assert_eq!(
            why(&w.push(&bad)),
            "job key or assignment digest is not a hash"
        );
    }
    let _a = w.call(Vec::new(), &["r1"]);
    assert_eq!(why(&w.assign("r1", &k)), "cancel was requested");
    assert!(w.record("r1").attempts.is_empty());
    w.start("r2");
    let _a = w.assign("r2", &k);
    let done = w.done("r2", &k);
    assert!(!w.finish(done).conflict);
    assert_eq!(
        why(&w.push(&attempt("r2", 2, &k, DIGEST))),
        "run is not active"
    );
}

#[test]
fn a_valid_job_final_marks_the_outputs_records_the_usage_and_applies_the_result() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let a = w.finish(w.done("r1", &k));
    assert!(!a.conflict && a.status == Status::Ok, "{a:?}");
    assert_eq!(w.files(), [out(1).id]);
    let record = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(1)];
    let seal = &record.file;
    assert_eq!(
        (record.size, record.refs, &seal.sha256),
        (out(1).size, 0, &out(1).sha256)
    );
    assert_eq!(w.wrote("result"), Some(b"r1".to_vec()));
    let rec = w.record("r1");
    assert_eq!(rec.state, RunState::Done);
    let end = rec.final_.unwrap();
    assert_eq!(
        (end.attempt, end.outcome, end.usage, end.ts_ms),
        (1, FinalOutcome::Done, usage(), 9)
    );
    assert_eq!(end.outputs, [out(1)]);
    assert!(w.active().is_empty());
    let head = &w.r.machine.state.component.head;
    assert_eq!(head.finished_runs, ["r1"]);
    assert_eq!(head.last_id, (1, 7));
    assert_eq!(head.last_ts_ms, 9);
}

/// `r1` ended `Done`, or `Failed` as lost after its last attempt.
fn ended_world(done: bool) -> World {
    let mut w = World::new();
    w.start("r1");
    for n in 1..=MAX_ATTEMPTS {
        let _a = w.assign("r1", &job_key(n as u8));
    }
    let k = job_key(MAX_ATTEMPTS as u8);
    let entry = if done {
        w.done("r1", &k)
    } else {
        leader(
            &w,
            "r1",
            FinalOutcome::Failed {
                reason: FailedReason::Lost,
            },
        )
    };
    assert!(!w.finish(entry).conflict);
    w
}

#[test]
fn a_late_report_lost_signal_or_new_attempt_for_an_ended_run_changes_nothing() {
    for done in [true, false] {
        let mut w = ended_world(done);
        let before = serde_json::to_value(w.record("r1")).unwrap();
        let finished = w.r.machine.state.component.head.finished_runs.len();
        let k = job_key(MAX_ATTEMPTS as u8);
        let mut late_done = w.done("r1", &k);
        late_done.result.diff = vec![w2("late")];
        let lost = FinalOutcome::Failed {
            reason: FailedReason::Lost,
        };
        let timeout = FinalOutcome::Failed {
            reason: FailedReason::Timeout,
        };
        for entry in [
            late_done,
            leader(&w, "r1", lost),
            leader(&w, "r1", timeout),
            leader(&w, "r1", FinalOutcome::Cancelled),
        ] {
            assert_eq!(why(&w.finish(entry)), "already final", "done: {done}");
        }
        let next = u32::try_from(w.record("r1").attempts.len()).unwrap() + 1;
        assert_eq!(
            why(&w.push(&attempt("r1", next, &k, DIGEST))),
            "run is not active"
        );
        assert_eq!(
            why(&w.push(&attempt("r1", 1, &k, DIGEST))),
            "run is not active"
        );
        let _a = w.call(Vec::new(), &["r1"]);
        assert_eq!(
            serde_json::to_value(w.record("r1")).unwrap(),
            before,
            "done: {done}"
        );
        assert_eq!(w.wrote("late"), None);
        assert!(w.active().is_empty());
        assert_eq!(
            w.r.machine.state.component.head.finished_runs.len(),
            finished
        );
    }
}

fn w2(key: &str) -> Write {
    w(key, "x")
}

#[test]
fn a_final_for_an_unknown_run_changes_nothing() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    entry.run = "nobody".into();
    assert_eq!(why(&w.finish(entry)), "run is not active");
    assert_eq!(w.active(), ["r1"]);
}

#[test]
fn a_forged_signature_or_another_attempts_key_is_a_no_op_and_the_real_final_still_applies() {
    let mut w = World::new();
    w.start("r1");
    let (first, second, forger) = (job_key(1), job_key(2), job_key(3));
    let _a = w.assign("r1", &first);
    let _a = w.assign("r1", &second);
    for signer in [&forger, &first] {
        let entry = w.done("r1", signer);
        assert_eq!(
            why(&w.finish(entry)),
            "report not signed by the assigned job node"
        );
        assert_eq!(w.state("r1"), RunState::Running);
        assert!(w.files().is_empty() && w.wrote("result").is_none());
    }
    let mut garbled = w.done("r1", &second);
    garbled.signature = Some("00".repeat(64));
    assert_eq!(
        why(&w.finish(garbled)),
        "report not signed by the assigned job node"
    );
    let mut short = w.done("r1", &second);
    short.signature = Some("zz".into());
    assert_eq!(
        why(&w.finish(short)),
        "report not signed by the assigned job node"
    );
    let real = w.done("r1", &second);
    assert!(!w.finish(real).conflict);
    assert_eq!(w.state("r1"), RunState::Done);
}

#[test]
fn a_report_bound_to_another_assignment_is_refused() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    let report = entry.report.clone().unwrap();
    entry.signature = Some(sign_report(&k, &[8; 32], &report).unwrap());
    assert_eq!(
        why(&w.finish(entry)),
        "report not signed by the assigned job node"
    );
}

#[test]
fn a_final_of_an_attempt_that_is_not_the_latest_is_stale_even_when_signed() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let old = w.done("r1", &k);
    let _a = w.assign("r1", &job_key(2));
    let mut old = FinalEntry {
        base_index: w.last,
        ..old
    };
    assert_eq!(why(&w.finish(old.clone())), "stale attempt");
    old.attempt = 2;
    assert_eq!(why(&w.finish(old)), "report is for another run");
    assert_eq!(w.state("r1"), RunState::Running);
}

#[test]
fn a_report_for_another_app_run_or_attempt_is_refused() {
    let k = job_key(1);
    let edits: [Edit; 3] = [
        ("app", |r| r.app = "other".into()),
        ("run", |r| r.run = "r2".into()),
        ("attempt", |r| r.attempt = 2),
    ];
    for (name, edit) in edits {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &k);
        let mut entry = w.done("r1", &k);
        let mut report = entry.report.take().unwrap();
        edit(&mut report);
        entry.signature = Some(sign_report(&k, &DIGEST, &report).unwrap());
        entry.report = Some(report);
        assert_eq!(why(&w.finish(entry)), "report is for another run", "{name}");
    }
}

#[test]
fn outputs_and_usage_must_be_the_reports() {
    let k = job_key(1);
    let edits: [Refusal; 7] = [
        ("id", "outputs differ from the report", |e| {
            e.outputs[0].id = fid(5);
            e.outputs[0].segments = vec![hex::encode([5; 32])];
        }),
        ("size", "outputs differ from the report", |e| {
            e.outputs[0].size += 1
        }),
        ("sha", "outputs differ from the report", |e| {
            e.outputs[0].sha256 = Bytes(vec![9; 32])
        }),
        ("missing", "outputs differ from the report", |e| {
            e.outputs.clear()
        }),
        ("extra", "outputs differ from the report", |e| {
            e.outputs.push(out(2))
        }),
        ("cpu", "usage differs from the report", |e| {
            e.usage.cpu_micros += 1
        }),
        ("fuel", "usage differs from the report", |e| {
            e.usage.fuel = 0
        }),
    ];
    for (name, reason, edit) in edits {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &k);
        let mut entry = w.done("r1", &k);
        edit(&mut entry);
        assert_eq!(why(&w.finish(entry)), reason, "{name}");
        assert_eq!(w.state("r1"), RunState::Running, "{name}");
        assert!(w.files().is_empty(), "{name}");
    }
}

#[test]
fn the_outcome_must_be_what_the_report_says() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    // A failed report for a done outcome, and the other way round.
    let mut entry = w.done("r1", &k);
    let failed = report("r1", 1, ReportStatus::Failed, Some(FailReason::Fuel), &[]);
    entry.signature = Some(sign_report(&k, &DIGEST, &failed).unwrap());
    entry.report = Some(failed.clone());
    entry.outputs.clear();
    assert_eq!(
        why(&w.finish(entry.clone())),
        "report does not match the outcome"
    );
    entry.outcome = FinalOutcome::Failed {
        reason: FailedReason::Memory,
    };
    assert_eq!(
        why(&w.finish(entry.clone())),
        "report does not match the outcome"
    );
    entry.outcome = FinalOutcome::Failed {
        reason: FailedReason::Fuel,
    };
    entry.base_index = w.last;
    assert!(!w.finish(entry).conflict);
    let rec = w.record("r1");
    assert_eq!(rec.state, RunState::Failed);
    assert_eq!(
        rec.final_.unwrap().outcome,
        FinalOutcome::Failed {
            reason: FailedReason::Fuel
        }
    );
    assert!(w.files().is_empty());
}

#[test]
fn every_job_reason_ends_the_run_failed_with_its_report() {
    let k = job_key(1);
    let cases = [
        (FailedReason::Fuel, FailReason::Fuel),
        (FailedReason::Memory, FailReason::Memory),
        (FailedReason::Trap, FailReason::Trap),
        (FailedReason::AppError, FailReason::AppError),
        (FailedReason::Integrity, FailReason::Integrity),
    ];
    for (reason, job) in cases {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &k);
        let mut entry = w.done("r1", &k);
        let failed = report("r1", 1, ReportStatus::Failed, Some(job), &[]);
        entry.signature = Some(sign_report(&k, &DIGEST, &failed).unwrap());
        entry.report = Some(failed);
        entry.outputs.clear();
        entry.outcome = FinalOutcome::Failed { reason };
        assert!(!w.finish(entry).conflict, "{reason:?}");
        assert_eq!(w.state("r1"), RunState::Failed);
    }
}

#[test]
fn a_job_outcome_without_a_report_and_a_leader_outcome_with_one_are_refused() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let mut bare = w.done("r1", &k);
    bare.report = None;
    assert_eq!(why(&w.finish(bare)), "a job outcome needs a signed report");
    let mut unsigned = w.done("r1", &k);
    unsigned.signature = None;
    assert_eq!(
        why(&w.finish(unsigned)),
        "a job outcome needs a signed report"
    );
    for reason in [FailedReason::Fuel, FailedReason::Integrity] {
        let entry = FinalEntry {
            outcome: FinalOutcome::Failed { reason },
            ..leader(&w, "r1", FinalOutcome::Done)
        };
        assert_eq!(why(&w.finish(entry)), "a job outcome needs a signed report");
    }
    let _a = w.call(Vec::new(), &["r1"]);
    let mut signed = leader(&w, "r1", FinalOutcome::Cancelled);
    signed.signature = Some("00".repeat(64));
    assert_eq!(why(&w.finish(signed)), "a leader outcome carries no report");
    assert_eq!(w.state("r1"), RunState::Running);
    let quota = FinalOutcome::Failed {
        reason: FailedReason::Quota,
    };
    let mut with_report = w.done("r1", &job_key(1));
    with_report.outcome = quota;
    assert_eq!(
        why(&w.finish(with_report)),
        "a leader outcome carries no report"
    );
    let mut entry = leader(&w, "r1", quota);
    entry.base_index = w.last;
    assert!(!w.finish(entry).conflict);
    assert_eq!(w.record("r1").final_.unwrap().outcome, quota);
    assert!(w.active().is_empty());
}

#[test]
fn a_cancelled_final_needs_a_requested_cancel_whoever_signs_it() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let unsigned = leader(&w, "r1", FinalOutcome::Cancelled);
    assert_eq!(why(&w.finish(unsigned)), "cancel was not requested");
    let signed = signed_cancel(&w, "r1", &k);
    assert_eq!(why(&w.finish(signed)), "cancel was not requested");
    assert_eq!(w.state("r1"), RunState::Running);
}

/// The job node's report of a run it stopped at the leader's cancel, in a final entry.
fn signed_cancel(w: &World, run: &str, signer: &SigningKey) -> FinalEntry {
    let rep = report(
        run,
        1,
        ReportStatus::Failed,
        Some(FailReason::Cancelled),
        &[],
    );
    FinalEntry {
        signature: Some(sign_report(signer, &DIGEST, &rep).unwrap()),
        report: Some(rep),
        outputs: Vec::new(),
        usage: usage(),
        ..leader(w, run, FinalOutcome::Cancelled)
    }
}

#[test]
fn an_unsigned_cancel_is_not_charged_and_a_signed_one_carries_the_reports_usage() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let _a = w.call(Vec::new(), &["r1"]);
    let mut unsigned = leader(&w, "r1", FinalOutcome::Cancelled);
    unsigned.usage = usage();
    assert_eq!(why(&w.finish(unsigned)), "a leader outcome is not charged");
    // The signed form is verified like any job outcome.
    let mut forged = signed_cancel(&w, "r1", &job_key(2));
    forged.base_index = w.last;
    assert_eq!(
        why(&w.finish(forged)),
        "report not signed by the assigned job node"
    );
    let mut other_usage = signed_cancel(&w, "r1", &k);
    other_usage.usage.fuel += 1;
    assert_eq!(why(&w.finish(other_usage)), "usage differs from the report");
    let mut done_report = signed_cancel(&w, "r1", &k);
    let rep = report("r1", 1, ReportStatus::Done, None, &[]);
    done_report.signature = Some(sign_report(&k, &DIGEST, &rep).unwrap());
    done_report.report = Some(rep);
    assert_eq!(
        why(&w.finish(done_report)),
        "report does not match the outcome"
    );
    assert_eq!(w.state("r1"), RunState::Running);
    let mut ok = signed_cancel(&w, "r1", &k);
    ok.base_index = w.last;
    assert!(!w.finish(ok).conflict);
    let rec = w.record("r1");
    assert_eq!(rec.state, RunState::Cancelled);
    assert_eq!(rec.final_.unwrap().usage, usage());
    assert!(w.active().is_empty());
}

#[test]
fn an_unsigned_cancel_ends_the_run_cancelled_with_no_charge() {
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &job_key(1));
    let _a = w.call(Vec::new(), &["r1"]);
    let entry = leader(&w, "r1", FinalOutcome::Cancelled);
    assert!(!w.finish(entry).conflict);
    let rec = w.record("r1");
    assert_eq!(rec.state, RunState::Cancelled);
    assert_eq!(rec.final_.unwrap().usage, ReportUsage::default());
}

#[test]
fn a_job_reported_cancel_as_a_failed_reason_also_needs_the_cancel() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let mut entry = signed_cancel(&w, "r1", &k);
    entry.outcome = FinalOutcome::Failed {
        reason: FailedReason::Cancelled,
    };
    assert_eq!(why(&w.finish(entry.clone())), "cancel was not requested");
    let _a = w.call(Vec::new(), &["r1"]);
    entry.base_index = w.last;
    assert!(!w.finish(entry).conflict);
    assert_eq!(w.state("r1"), RunState::Cancelled);
}

#[test]
fn a_queued_run_can_be_cancelled_with_no_attempt() {
    let mut w = World::new();
    w.start("r1");
    let _a = w.call(Vec::new(), &["r1"]);
    let mut entry = leader(&w, "r1", FinalOutcome::Cancelled);
    entry.attempt = 0;
    assert!(!w.finish(entry).conflict);
    assert_eq!(w.state("r1"), RunState::Cancelled);
}

#[test]
fn a_done_report_that_beats_the_cancel_still_ends_the_run_done() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let _a = w.call(Vec::new(), &["r1"]);
    assert!(!w.finish(w.done("r1", &k)).conflict);
    assert_eq!(w.state("r1"), RunState::Done);
}

#[test]
fn lost_needs_every_attempt_used_and_timeout_a_run_that_was_assigned() {
    let mut w = World::new();
    w.start("r1");
    let lost = FailedReason::Lost;
    let timeout = FailedReason::Timeout;
    for reason in [timeout, FailedReason::TooLarge] {
        let entry = leader(&w, "r1", FinalOutcome::Failed { reason });
        assert_eq!(
            why(&w.finish(FinalEntry {
                attempt: 0,
                ..entry
            })),
            "the run was never assigned"
        );
    }
    for n in 1..=MAX_ATTEMPTS {
        let _a = w.assign("r1", &job_key(n as u8));
        let early = leader(&w, "r1", FinalOutcome::Failed { reason: lost });
        let expected = if n < MAX_ATTEMPTS {
            "the run has attempts left"
        } else {
            ""
        };
        if n < MAX_ATTEMPTS {
            assert_eq!(why(&w.finish(early)), expected);
        }
    }
    let entry = leader(&w, "r1", FinalOutcome::Failed { reason: lost });
    assert!(!w.finish(entry).conflict);
    assert_eq!(w.state("r1"), RunState::Failed);
    assert_eq!(
        w.record("r1").final_.unwrap().outcome,
        FinalOutcome::Failed { reason: lost }
    );

    for reason in [timeout, FailedReason::TooLarge] {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &job_key(1));
        let entry = leader(&w, "r1", FinalOutcome::Failed { reason });
        assert!(!w.finish(entry).conflict);
        assert_eq!(w.state("r1"), RunState::Failed);
    }
}

/// The leader's `timeout` of a run whose job node signed that its latest attempt ran to its
/// wall cap, carrying that report.
pub(super) fn signed_timeout(w: &World, run: &str, signer: &SigningKey) -> FinalEntry {
    let n = u32::try_from(w.record(run).attempts.len()).unwrap();
    let rep = report(run, n, ReportStatus::Failed, Some(FailReason::Timeout), &[]);
    FinalEntry {
        signature: Some(sign_report(signer, &DIGEST, &rep).unwrap()),
        report: Some(rep),
        usage: usage(),
        ..leader(
            w,
            run,
            FinalOutcome::Failed {
                reason: FailedReason::Timeout,
            },
        )
    }
}

#[test]
fn a_wall_capped_timeout_carries_its_jobs_signed_report_and_its_usage() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let forged = signed_timeout(&w, "r1", &job_key(2));
    assert_eq!(
        why(&w.finish(forged)),
        "report not signed by the assigned job node"
    );
    let mut other_usage = signed_timeout(&w, "r1", &k);
    other_usage.usage.fuel += 1;
    assert_eq!(why(&w.finish(other_usage)), "usage differs from the report");
    // A report of another end does not make a timeout.
    let mut trap = signed_timeout(&w, "r1", &k);
    let rep = report("r1", 1, ReportStatus::Failed, Some(FailReason::Trap), &[]);
    trap.signature = Some(sign_report(&k, &DIGEST, &rep).unwrap());
    trap.report = Some(rep);
    assert_eq!(why(&w.finish(trap)), "report does not match the outcome");
    assert_eq!(w.state("r1"), RunState::Running);
    assert!(!w.finish(signed_timeout(&w, "r1", &k)).conflict);
    let end = w.record("r1").final_.unwrap();
    assert_eq!(w.state("r1"), RunState::Failed);
    assert_eq!(end.usage, usage(), "the usage its job node signed");
    assert!(end.carries_report());
    assert!(w.files().is_empty());
}

#[test]
fn a_leader_outcome_has_no_outputs_and_a_lost_or_timed_out_run_no_usage() {
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &job_key(1));
    let _a = w.call(Vec::new(), &["r1"]);
    let mut entry = leader(&w, "r1", FinalOutcome::Cancelled);
    entry.outputs = vec![out(1)];
    assert_eq!(why(&w.finish(entry)), "a leader outcome has no outputs");
    let mut charged = leader(
        &w,
        "r1",
        FinalOutcome::Failed {
            reason: FailedReason::Timeout,
        },
    );
    charged.usage = usage();
    assert_eq!(why(&w.finish(charged)), "a leader outcome is not charged");
    assert!(w.files().is_empty());
    assert_eq!(w.state("r1"), RunState::Running);
}

#[test]
fn an_output_the_app_holds_is_that_file_and_one_listed_twice_is_refused() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let held = Box::new(CallEntry {
        base_digest: None,
        body: None,
        body_hash: None,
        egressed: None,
        opened: None,
        page_key: false,
        ring_events: false,
        via: None,
        outcome: Outcome {
            files: vec![out(1)],
            ..Outcome::default()
        },
        ..call_entry(w.last)
    });
    let _a = w.push(&ComponentCmd::Call(held));
    let entry = w.done("r1", &k);
    // A file is named by its bytes: the output is the file a call made, now also an output.
    let a = w.finish(entry);
    assert!(!a.conflict && a.status == Status::Ok, "{a:?}");
    let record = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(1)];
    assert!(record.file.output);

    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    let twice = vec![out(1), out(1)];
    let rep = report("r1", 1, ReportStatus::Done, None, &twice);
    entry.signature = Some(sign_report(&k, &DIGEST, &rep).unwrap());
    entry.report = Some(rep);
    entry.outputs = twice;
    assert_eq!(why(&w.finish(entry)), "output is already a file");
}

#[test]
fn an_output_whose_id_is_not_a_blob_id_is_refused() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    let mut bad = out(1);
    bad.id = "not-a-blob-id".into();
    entry.outputs = vec![bad];
    assert_eq!(why(&w.finish(entry)), "output id is not a blob id");
}

fn call_entry(base: u64) -> CallEntry {
    let ComponentCmd::Call(c) =
        crate::component::decode_entry(&super::call(base, None, Vec::new())).unwrap()
    else {
        unreachable!()
    };
    *c
}

#[test]
fn a_final_on_a_state_that_moved_on_conflicts_and_leaves_the_run_active() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let stale = w.done("r1", &k);
    // Another entry applies first.
    let _a = w.call(Vec::new(), &[]);
    let a = w.finish(stale.clone());
    assert!(a.conflict, "a stale base is a conflict: {a:?}");
    assert_eq!(a.error["detail"], "conflict: retry");
    assert_eq!(w.state("r1"), RunState::Running);
    assert_eq!(w.active(), ["r1"]);
    assert!(w.files().is_empty() && w.wrote("result").is_none());
    assert!(w.record("r1").final_.is_none());
    assert!(w.r.machine.state.component.head.finished_runs.is_empty());
    // The next leader re-drives it on the current state.
    let again = FinalEntry {
        base_index: w.last,
        ..stale
    };
    assert!(!w.finish(again).conflict);
    assert_eq!(w.state("r1"), RunState::Done);
}

#[test]
fn the_outputs_are_registered_even_when_the_result_method_failed() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    entry.result = Outcome {
        status: Status::AppError,
        diff: vec![w2("nope")],
        ..Outcome::default()
    };
    let a = w.finish(entry);
    assert!(!a.conflict);
    assert_eq!(a.status, Status::AppError);
    assert_eq!(w.state("r1"), RunState::Done);
    assert_eq!(w.files(), [out(1).id]);
    assert_eq!(w.wrote("nope"), None);
}

#[test]
fn the_result_method_s_own_starts_and_cancels_apply_after_the_run_is_over() {
    let mut w = World::new();
    w.start("r1");
    w.start("r2");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    entry.result.compute_starts = vec![started("r3")];
    entry.result.compute_cancels = vec!["r2".into(), "r1".into()];
    assert!(!w.finish(entry).conflict);
    assert_eq!(w.active(), ["r2", "r3"]);
    assert!(w.record("r2").cancel_requested);
    assert!(
        !w.record("r1").cancel_requested,
        "a finished run is not cancelled"
    );
}

#[test]
fn the_result_method_frees_the_slot_of_the_run_that_ended_for_its_own_start() {
    let mut w = World::new();
    let all: Vec<_> = (0..host::MAX_ACTIVE_RUNS)
        .map(|i| started(&format!("r{i:02}")))
        .collect();
    let _a = w.call(all, &[]);
    let k = job_key(1);
    let _a = w.assign("r00", &k);
    let mut entry = w.done("r00", &k);
    entry.result.compute_starts = vec![started("next")];
    assert!(!w.finish(entry).conflict);
    assert!(w.active().contains(&"next".to_owned()));
    assert_eq!(w.active().len(), host::MAX_ACTIVE_RUNS);
}

fn finish_quickly(w: &mut World, run: &str) {
    let _a = w.assign(run, &job_key(1));
    let mut entry = w.done(run, &job_key(1));
    entry.outputs.clear();
    let rep = report(run, 1, ReportStatus::Done, None, &[]);
    entry.signature = Some(sign_report(&job_key(1), &DIGEST, &rep).unwrap());
    entry.report = Some(rep);
    entry.result = Outcome::default();
    assert!(!w.finish(entry).conflict);
}

#[test]
fn the_host_sees_the_active_runs_only() {
    let mut w = World::new();
    w.start("r1");
    w.start("r2");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    assert!(!w.finish(w.done("r1", &k)).conflict);
    let seen = w.r.machine.runs_provider(None).active().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].run, "r2");
    assert_eq!(seen[0].method, "digest");
    assert_eq!(
        seen[0].args_sha256,
        calimero_identity::sha256(b"{\"n\":1}").to_vec()
    );
    assert_eq!(seen[0].inputs, [fid(INPUT)]);
}

#[test]
fn the_entries_have_a_fixed_wire_shape() {
    let k = job_key(1);
    let attempt = attempt("r1", 1, &k, DIGEST);
    let wire = serde_json::to_value(&attempt).unwrap();
    assert_eq!(
        wire,
        json!({
            "op": "computeAttempt", "args": { "run": "r1", "attempt": 1, "node": 41,
            "jobKey": hex::encode(k.verifying_key().to_bytes()),
            "assignmentDigest": hex::encode(DIGEST), "tsMs": 101,
            "jobAttestation": serde_json::to_value(job_doc(&k, 41)).unwrap(), "owner": "bob" }
        })
    );
    let wire = |o| serde_json::to_value(o).unwrap();
    assert_eq!(wire(FinalOutcome::Done), json!({ "kind": "done" }));
    assert_eq!(
        wire(FinalOutcome::Cancelled),
        json!({ "kind": "cancelled" })
    );
    assert_eq!(
        wire(FinalOutcome::Failed {
            reason: FailedReason::AppError
        }),
        json!({ "kind": "failed", "reason": "app-error" })
    );
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let entry = ComponentCmd::ComputeFinal(Box::new(leader(&w, "r1", FinalOutcome::Cancelled)));
    let back = crate::component::decode_entry(&crate::component::encode_entry(&entry)).unwrap();
    assert!(matches!(back, ComponentCmd::ComputeFinal(_)));
    assert_eq!(serde_json::to_value(&entry).unwrap()["op"], "computeFinal");
}

#[test]
fn a_run_record_has_the_documented_shape() {
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &job_key(1));
    let shown = serde_json::to_value(w.record("r1")).unwrap();
    for key in [
        "run",
        "method",
        "args",
        "argsHash",
        "inputs",
        "caps",
        "resultMethod",
        "bundle",
        "caller",
        "owner",
        "startTsMs",
        "state",
        "cancelRequested",
        "attempts",
        "final",
    ] {
        assert!(shown.get(key).is_some(), "missing {key}: {shown}");
    }
    assert_eq!(shown["state"], "running");
    assert_eq!(shown["final"], Value::Null);
    assert_eq!(
        shown["caps"],
        json!({ "fuel": 5, "memoryMib": 64, "wallSecs": 7 })
    );
}

#[test]
fn state_logged_before_runs_existed_still_decodes() {
    let head: ComponentHead = serde_json::from_str(r#"{"lastTsMs":5}"#).unwrap();
    assert!(head.active_runs.is_empty() && head.finished_runs.is_empty());
    let outcome: Outcome = serde_json::from_str(r#"{"status":"ok"}"#).unwrap();
    assert!(outcome.compute_starts.is_empty() && outcome.compute_cancels.is_empty());
}

#[test]
fn a_started_run_of_the_host_becomes_the_nodes_start() {
    let run = host::StartedRun {
        run: "r1".into(),
        method: "digest".into(),
        args: b"args".to_vec(),
        inputs: vec![host::RunInput {
            id: "ab".repeat(32),
            size: 7,
            sha256: vec![0xcd; 32],
        }],
        caps: host::ComputeCaps {
            fuel: 5,
            memory_mib: 64,
            wall_secs: 7,
            result: "onDone".into(),
        },
    };
    let start = ComputeStart::from(run);
    assert_eq!(start.inputs[0].sha256, "cd".repeat(32));
    assert_eq!(start.result_method, "onDone");
    assert_eq!(
        start.caps,
        RunCaps {
            fuel: 5,
            memory_mib: 64,
            wall_secs: 7
        }
    );
    assert_eq!(start.args.0, b"args");
}

#[test]
fn a_run_started_by_init_is_recorded_with_inits_bundle_and_can_be_cancelled() {
    let mut r = Rig::new();
    let mut init: ComponentCmd = crate::component::decode_entry(&init(0)).unwrap();
    if let ComponentCmd::Init { outcome, .. } = &mut init {
        // The app holds no file yet when init runs.
        let boot = ComputeStart {
            inputs: Vec::new(),
            ..started("boot")
        };
        outcome.compute_starts = vec![boot];
    }
    let a = r.apply(1, &crate::component::encode_entry(&init));
    assert!(!a.conflict, "{a:?}");
    let rec = r
        .machine
        .run_record("boot")
        .expect("init's run was dropped");
    assert_eq!((rec.bundle.as_str(), rec.state), ("b", RunState::Queued));
    assert_eq!(r.machine.active_runs(), ["boot"]);
    let mut w = World { r, last: 1 };
    let _a = w.call(Vec::new(), &["boot"]);
    assert!(w.record("boot").cancel_requested);
}

#[test]
fn an_init_that_conflicts_starts_nothing_and_leaves_no_bundle() {
    let mut r = Rig::new();
    let mut init: ComponentCmd = crate::component::decode_entry(&init(7)).unwrap();
    if let ComponentCmd::Init { outcome, .. } = &mut init {
        outcome.compute_starts = vec![started("boot")];
    }
    assert!(r.apply(1, &crate::component::encode_entry(&init)).conflict);
    assert!(r.machine.active_runs().is_empty());
    assert_eq!(r.machine.state.bundle, None);
}

/// A host core on `w`'s state, running a call the way the node runs one.
fn host_on(w: &World, ending: Option<&str>) -> host::HostCore {
    struct NoDir;
    impl host::Directory for NoDir {
        fn org(&self) -> Option<String> {
            None
        }
        fn app_owner(&self) -> String {
            "alice".into()
        }
        fn org_role(&self, _: &str) -> Option<host::OrgRole> {
            None
        }
        fn in_team(&self, _: &str, _: &str) -> bool {
            false
        }
        fn team_exists(&self, _: &str) -> bool {
            false
        }
        fn orgs_of(&self, _: &str) -> Vec<(String, host::OrgRole)> {
            Vec::new()
        }
    }
    let abi = host::Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "digest": { "kind": "compute",
                "compute": { "fuel": 5, "memoryMib": 64, "wallSecs": 7, "result": "onDone" } },
            "onDone": { "kind": "call", "computeResult": true },
        }
    }))
    .unwrap();
    let inv = host::Invocation {
        kind: host::InvocationKind::Call,
        method: "onDone".into(),
        args: Vec::new(),
        caller: host::Caller::System,
        entry_ts_ms: 5,
        id_term: 2,
        id_seq: 9,
        seed: [1; 32],
        timer: None,
        compute: None,
    };
    host::HostCore::new("app", w.r.machine.view(), w.last, inv, Arc::new(NoDir))
        .unwrap()
        .with_compute(Arc::new(abi), w.r.machine.runs_provider(ending))
}

#[test]
fn a_result_method_starts_a_new_run_of_the_job_that_just_ended_in_a_full_app() {
    let mut w = World::new();
    let all: Vec<_> = (0..host::MAX_ACTIVE_RUNS)
        .map(|i| ComputeStart {
            inputs: Vec::new(),
            args: Bytes(i.to_string().into_bytes()),
            ..started(&format!("r{i:02}"))
        })
        .collect();
    let _a = w.call(all, &[]);
    let args = b"0";
    // Not excluded, the app is full and the same job answers the old run.
    let mut full = host_on(&w, None);
    assert_eq!(
        full.compute_start("digest", args, &[]).unwrap().unwrap(),
        "r00"
    );
    // As the result method of r00 it starts a new run of the same job: its slot is free.
    let mut ending = host_on(&w, Some("r00"));
    let fresh = ending.compute_start("digest", args, &[]).unwrap().unwrap();
    assert_eq!(fresh, "2.9.0");
    let out = ending.finish(host::Status::Ok, Vec::new(), host::Usage::default());
    let k = job_key(1);
    let _a = w.assign("r00", &k);
    let mut entry = w.done("r00", &k);
    entry.result = Outcome::from_host(out);
    assert!(!w.finish(entry).conflict);
    assert!(w.active().contains(&"2.9.0".to_owned()));
    assert_eq!(w.state("r00"), RunState::Done);
}

/// Copies every row of `from`'s group state into a fresh one, as a snapshot install does.
fn install_rows(from: &Rig) -> Rig {
    let mut to = Rig::new();
    let mut rows = Vec::new();
    from.engine
        .group_state(5)
        .scan(&[], |k, v| {
            rows.push((k.to_vec(), v.to_vec()));
            Ok(true)
        })
        .unwrap();
    let state = to.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    for (k, v) in rows {
        tx.put(k, v);
    }
    tx.commit().unwrap();
    calimero_log::Machine::restore(&mut to.machine, &[]).unwrap();
    to
}

#[test]
fn a_snapshot_installed_on_another_machine_carries_the_runs() {
    let mut w = World::new();
    w.start("r1");
    w.start("r2");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    assert!(!w.finish(w.done("r1", &k)).conflict);
    let _a = w.assign("r2", &k);
    let b = install_rows(&w.r);
    assert_eq!(b.machine.active_runs(), ["r2"]);
    assert_eq!(b.machine.state.component.head.finished_runs, ["r1"]);
    for id in ["r1", "r2"] {
        assert_eq!(b.machine.run_record(id), Some(w.record(id)));
    }
    assert_eq!(
        b.machine.state.component.head,
        w.r.machine.state.component.head
    );
}

#[test]
fn a_replica_installed_partway_through_the_ring_expires_the_same_runs() {
    let total = FINISHED_RUNS_KEPT + 30;
    let mut a = feed_part(0, 150);
    let b_rig = install_rows(&a.r);
    let mut b = World {
        r: b_rig,
        last: a.last,
    };
    for w in [&mut a, &mut b] {
        feed_more(w, 150, total);
    }
    let heads = [&a, &b].map(|w| w.r.machine.state.component.head.clone());
    assert_eq!(heads[0], heads[1]);
    for i in 0..total {
        let id = format!("r{i:03}");
        assert_eq!(
            a.r.machine.run_record(&id),
            b.r.machine.run_record(&id),
            "{id}"
        );
    }
    assert_eq!(a.r.machine.run_record("r029"), None);
    assert!(a.r.machine.run_record("r030").is_some());
}

fn feed_part(from: usize, to: usize) -> World {
    let mut w = World::new();
    feed_more(&mut w, from, to);
    w
}

fn feed_more(w: &mut World, from: usize, to: usize) {
    for batch in (from..to).collect::<Vec<_>>().chunks(40) {
        let starts: Vec<_> = batch.iter().map(|i| started(&format!("r{i:03}"))).collect();
        let _a = w.call(starts, &[]);
        for i in batch {
            finish_quickly(w, &format!("r{i:03}"));
        }
    }
}

/// A job final of `run` whose report (and entry) carry `usage`, signed.
fn with_usage(w: &World, run: &str, k: &SigningKey, usage: ReportUsage) -> FinalEntry {
    let mut entry = w.done(run, k);
    let mut rep = entry.report.take().unwrap();
    rep.usage = usage;
    entry.signature = Some(sign_report(k, &DIGEST, &rep).unwrap());
    entry.report = Some(rep);
    entry.usage = usage;
    entry
}

#[test]
fn the_usage_of_a_run_cannot_pass_what_its_caps_allow() {
    let k = job_key(1);
    // The caps are fuel 5, 64 MiB and 7 s, and a report may come 60 s after the wall cap.
    let wall = 67_000_000u64;
    let over = [
        ("fuel", ReportUsage { fuel: 6, ..usage() }),
        (
            "cpu",
            ReportUsage {
                cpu_micros: wall + 1,
                ..usage()
            },
        ),
        (
            "gib",
            ReportUsage {
                gib_micros: 64 * wall / 1024 + 1,
                ..usage()
            },
        ),
    ];
    for (name, bad) in over {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &k);
        let entry = with_usage(&w, "r1", &k, bad);
        assert_eq!(
            why(&w.finish(entry)),
            "usage is over what the run's caps allow",
            "{name}"
        );
        assert_eq!(w.state("r1"), RunState::Running);
    }
    let edge = ReportUsage {
        fuel: 5,
        cpu_micros: wall,
        gib_micros: 64 * wall / 1024,
    };
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let entry = with_usage(&w, "r1", &k, edge);
    assert!(!w.finish(entry).conflict);
}

#[test]
fn the_outputs_of_a_run_are_bounded_in_count_each_size_and_total() {
    let k = job_key(1);
    let sized = |n: usize, size: u64| -> Vec<FileMark> {
        (0..n)
            .map(|i| FileMark::fixture(u8::try_from(i % 250).unwrap(), size))
            .collect()
    };
    let cases = [
        ("count", sized(host::MAX_NEW_FILES + 1, 1)),
        ("size", sized(1, host::MAX_FILE_BYTES + 1)),
        ("total", sized(45, host::MAX_FILE_BYTES)),
    ];
    for (name, outputs) in cases {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &k);
        let mut entry = w.done("r1", &k);
        entry.outputs = outputs;
        assert_eq!(
            why(&w.finish(entry)),
            "outputs are over the limits of a run",
            "{name}"
        );
        assert!(w.files().is_empty());
    }
    // At the limits it applies.
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let outputs = sized(1, host::MAX_FILE_BYTES);
    let mut entry = w.done("r1", &k);
    let rep = report("r1", 1, ReportStatus::Done, None, &outputs);
    entry.signature = Some(sign_report(&k, &DIGEST, &rep).unwrap());
    entry.report = Some(rep);
    entry.outputs = outputs;
    assert!(!w.finish(entry).conflict);
}

#[test]
fn an_unreadable_run_record_makes_the_host_fail_closed() {
    let mut w = World::new();
    w.start("r1");
    let state = w.r.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let key = tables::record_key("runs", &[KeyPart::Str("r1".into())]);
    tx.put_hidden(rows::TABLES, &key, b"not cbor");
    tx.commit().unwrap();
    let runs = w.r.machine.runs_provider(None);
    assert!(runs.active().is_err());
    assert!(runs.job("j").is_err(), "the next read ends on the fault");
    assert!(runs.active().is_err());
    runs.forget_fault();
    assert_eq!(runs.job("j"), Ok(None), "forgotten, it does not");
}

/// Each table records its layout's version with its first write, and a group whose table holds
/// another version than this release reads is refused as it opens, naming the table
/// ([An app group's tables](https://calimero-network.github.io/core/protocol/storage/#an-app-groups-tables)).
#[test]
fn a_table_at_another_version_is_refused_as_the_group_opens() {
    use calimero_collections::encoding::value;
    let mut w = World::new();
    w.start("r1");
    let state = w.r.engine.group_state(5);
    let version = crate::system::rows::version_key("runs");
    let written = state.try_get_hidden(rows::TABLES, &version).unwrap();
    assert_eq!(
        written,
        Some(value::to_vec(&1_u32).unwrap()),
        "written with the first run"
    );
    calimero_log::Machine::restore(&mut w.r.machine, &[]).unwrap();
    assert!(
        w.r.machine.run_record("r1").is_some(),
        "the same version opens"
    );

    let mut tx = StateTx::new(&state);
    tx.put_hidden(rows::TABLES, &version, &value::to_vec(&2_u32).unwrap());
    tx.commit().unwrap();
    let e = calimero_log::Machine::restore(&mut w.r.machine, &[])
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("table runs is at version 2, and this release reads version 1"),
        "{e}"
    );
}

#[test]
fn a_failed_reports_message_is_recorded_with_the_final() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    let failed = Report {
        message: "Denied: no".into(),
        ..report(
            "r1",
            1,
            ReportStatus::Failed,
            Some(FailReason::AppError),
            &[],
        )
    };
    entry.signature = Some(sign_report(&k, &DIGEST, &failed).unwrap());
    entry.report = Some(failed);
    entry.outputs.clear();
    entry.outcome = FinalOutcome::Failed {
        reason: FailedReason::AppError,
    };
    assert!(!w.finish(entry).conflict);
    assert_eq!(w.record("r1").final_.unwrap().message, "Denied: no");
}

#[test]
fn the_host_is_told_which_runs_are_being_cancelled() {
    let mut w = World::new();
    w.start("r1");
    let _a = w.call(Vec::new(), &["r1"]);
    let seen = w.r.machine.runs_provider(None).active().unwrap();
    assert!(seen[0].cancel_requested);
}

#[test]
fn a_run_whose_acquire_was_refused_for_good_can_end_refused_only_before_any_attempt() {
    for reason in [FailedReason::Refused, FailedReason::NotGranted] {
        let refused = FinalOutcome::Failed { reason };
        let mut w = World::new();
        w.start("r1");
        let mut entry = leader(&w, "r1", refused);
        entry.attempt = 0;
        let mut charged = entry.clone();
        charged.usage = usage();
        assert_eq!(why(&w.finish(charged)), "a leader outcome is not charged");
        let mut with_outputs = FinalEntry {
            base_index: w.last,
            ..entry.clone()
        };
        with_outputs.outputs = vec![out(1)];
        assert_eq!(
            why(&w.finish(with_outputs)),
            "a leader outcome has no outputs"
        );
        entry.base_index = w.last;
        assert!(!w.finish(entry).conflict);
        let rec = w.record("r1");
        assert_eq!(rec.state, RunState::Failed);
        assert_eq!(rec.final_.unwrap().outcome, refused);
        assert!(w.active().is_empty());

        let mut w = World::new();
        w.start("r2");
        let _a = w.assign("r2", &job_key(1));
        let late = leader(&w, "r2", refused);
        assert_eq!(why(&w.finish(late)), "the run was assigned");
    }
}

/// A call at `ts_ms` that writes `write`.
fn touch(w: &mut World, ts_ms: u64, write: Write) -> Applied {
    let mut cmd: ComponentCmd =
        crate::component::decode_entry(&file_call(w.last, ts_ms, Status::Ok, vec![], vec![write]))
            .unwrap();
    if let ComponentCmd::Call(c) = &mut cmd {
        c.id_seq = w.last;
    }
    w.push(&cmd)
}

fn input_held(w: &World) -> bool {
    held(&w.r).contains(&fid(INPUT))
}

fn input_refs(w: &World) -> u64 {
    w.r.machine.state.component.blobs.records[&FileMark::fixture_id(INPUT)].refs
}

#[test]
fn an_input_of_an_active_run_is_kept_until_the_idle_time_after_the_run_is_final() {
    let mut w = World::new();
    assert!(!touch(&mut w, 1, store_ref("k", INPUT)).conflict);
    w.start("r1");
    assert!(!touch(&mut w, 2, remove("k")).conflict);
    assert_eq!(input_refs(&w), 1, "only the run refers to it now");
    // The idle time after the last reference went is long past, yet the run holds the file.
    assert!(!touch(&mut w, 3 * BLOB_IDLE_MS, store_ref("a", 1)).conflict);
    assert!(input_held(&w), "an active run's input was forgotten");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut done = w.done("r1", &k);
    done.ts_ms = 4 * BLOB_IDLE_MS;
    assert!(!w.finish(done).conflict);
    assert!(input_held(&w), "released only when the run ended");
    assert!(!touch(&mut w, 5 * BLOB_IDLE_MS - 1, store_ref("b", 2)).conflict);
    assert!(input_held(&w), "inside the idle time");
    assert!(!touch(&mut w, 5 * BLOB_IDLE_MS + 1, store_ref("c", 3)).conflict);
    assert!(
        !input_held(&w),
        "a final run's input is forgotten after the idle time"
    );
    assert!(queued(&w.r).contains(&fid(INPUT)));
}

#[test]
fn every_way_a_run_ends_releases_its_inputs() {
    let refused = FinalOutcome::Failed {
        reason: FailedReason::Refused,
    };
    let mut w = World::new();
    w.start("r1");
    w.start("r2");
    assert_eq!(input_refs(&w), 2);
    let mut entry = leader(&w, "r1", refused);
    entry.attempt = 0;
    entry.base_index = w.last;
    assert!(!w.finish(entry).conflict);
    assert_eq!(input_refs(&w), 1, "the other run still holds it");
    let _a = w.assign("r2", &job_key(1));
    let _a = w.call(Vec::new(), &["r2"]);
    let mut entry = leader(&w, "r2", FinalOutcome::Cancelled);
    entry.base_index = w.last;
    assert!(!w.finish(entry).conflict);
    assert_eq!(input_refs(&w), 0);
}

#[test]
fn a_start_of_an_input_the_app_no_longer_holds_is_dropped() {
    let mut w = World::new();
    let mut gone = started("r1");
    gone.inputs[0].id = fid(0xcd);
    let _a = w.call(vec![gone], &[]);
    assert!(w.active().is_empty() && w.r.machine.run_record("r1").is_none());
}

/// A final of `r1` whose result method stores the output `out(1)` as `key`, if given.
fn final_storing(w: &mut World, key: Option<&str>) -> FinalEntry {
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    entry.ts_ms = 10;
    entry.result.diff = key.map(|key| store_ref(key, 1)).into_iter().collect();
    entry
}

#[test]
fn a_result_method_that_stores_an_output_keeps_it_past_the_idle_time() {
    let mut w = World::new();
    w.start("r1");
    let entry = final_storing(&mut w, Some("kept"));
    assert!(!w.finish(entry).conflict);
    let record = &w.r.machine.state.component.blobs.records[&FileMark::fixture_id(1)];
    assert_eq!(record.refs, 1, "counted in the entry that registered it");
    assert!(!touch(&mut w, 10 + 3 * BLOB_IDLE_MS, store_ref("later", 2)).conflict);
    assert!(
        held(&w.r).contains(&fid(1)),
        "a stored output was forgotten"
    );
    assert!(!queued(&w.r).contains(&fid(1)));
}

#[test]
fn a_result_methods_call_units_are_in_the_book_and_nothing_else_of_it_is() {
    let mut w = World::new();
    let book = |w: &World| w.r.machine.state.component.head.usage.on(0);
    let ends = |w: &mut World, run: &str, units: u64| {
        w.start(run);
        let _a = w.assign(run, &job_key(1));
        let mut entry = w.done(run, &job_key(1));
        entry.result.usage.fuel = 9;
        entry.result.usage.call_units = units;
        entry
    };
    let entry = ends(&mut w, "r1", 0);
    let before = book(&w);
    assert!(!w.finish(entry).conflict);
    assert_eq!(book(&w), before, "an entry that carries none adds nothing");

    let mut stale = ends(&mut w, "r2", 3);
    let before = book(&w);
    let entry = stale.clone();
    stale.base_index -= 1;
    assert!(w.finish(stale).conflict);
    assert_eq!(book(&w), before, "a conflict adds nothing");
    let mut entry = entry;
    entry.base_index = w.r.machine.state.last_index;
    assert!(!w.finish(entry).conflict);
    let mut expected = before;
    expected.call_units += 3;
    assert_eq!(book(&w), expected);

    let mut refused = ends(&mut w, "r3", 3);
    let before = book(&w);
    refused.result.joins = vec![JoinMark {
        id: fid(9),
        parts: vec![fid(8)],
    }];
    assert!(w.finish(refused).conflict, "a join without its file");
    assert_eq!(book(&w), before, "nor does a result thrown away");
}

#[test]
fn an_output_the_result_method_does_not_store_is_forgotten_and_its_quota_released() {
    let mut w = World::new();
    w.start("r1");
    let entry = final_storing(&mut w, None);
    assert!(!w.finish(entry).conflict);
    assert_eq!(w.files(), [fid(1)], "registered, idle");
    assert!(!touch(&mut w, 10 + BLOB_IDLE_MS + 1, store_ref("later", 2)).conflict);
    assert!(w.files().is_empty(), "an unstored output stayed");
    assert!(queued(&w.r).contains(&fid(1)));
    w.last += 1;
    let freed = w.r.apply(w.last, &collected(&[fid(1)]));
    assert_eq!(freed.result["freed"], json!(out(1).size));
}

#[test]
fn the_result_method_sees_the_outputs_as_sealed_files_of_the_app() {
    let mut w = World::new();
    w.start("r1");
    assert!(w
        .r
        .machine
        .blob_view()
        .get(&FileMark::fixture_id(1))
        .is_none());
    let view = w.r.machine.blob_view_with_outputs(&[out(1)], &[], 10);
    let record = &view[&FileMark::fixture_id(1)];
    assert_eq!(record.size, out(1).size);
    assert!(
        w.r.machine
            .blob_view()
            .get(&FileMark::fixture_id(1))
            .is_none(),
        "the view is a copy"
    );
}

/// Ends run `run` done with output 1, as a run that read files from `sources`.
fn done_reading(w: &mut World, run: &str, sources: &[&str]) {
    w.start(run);
    let k = job_key(1);
    let _a = w.assign(run, &k);
    let mut entry = w.done(run, &k);
    entry.origins.sources = sources.iter().map(|s| (*s).to_owned()).collect();
    let a = w.finish(entry);
    assert!(!a.conflict && a.status == Status::Ok, "{a:?}");
}

fn origins_of_output(w: &World) -> Vec<String> {
    let records = &w.r.machine.state.component.blobs.records;
    records[&FileMark::fixture_id(1)].file.sources.clone()
}

#[test]
fn a_done_final_gives_its_outputs_the_origins_it_names_and_never_takes_one_away() {
    let mut w = World::new();
    done_reading(&mut w, "r1", &["a"]);
    assert_eq!(origins_of_output(&w), ["a"]);
    done_reading(&mut w, "r2", &["b", "a"]);
    assert_eq!(origins_of_output(&w), ["a", "b"], "the same file adds");
    done_reading(&mut w, "r3", &[]);
    assert_eq!(origins_of_output(&w), ["a", "b"], "a run that read nothing");
}

#[test]
fn a_file_the_result_method_makes_takes_the_origins_of_the_run() {
    let mut w = World::new();
    w.start("r1");
    let k = job_key(1);
    let _a = w.assign("r1", &k);
    let mut entry = w.done("r1", &k);
    entry.origins.sources = vec!["a".to_owned()];
    entry.result.files = vec![FileMark::fixture(7, 3)];
    let a = w.finish(entry);
    assert!(!a.conflict && a.status == Status::Ok, "{a:?}");
    let records = &w.r.machine.state.component.blobs.records;
    let made = &records[&FileMark::fixture_id(7)].file;
    assert_eq!(made.sources, ["a"]);
}

#[test]
fn the_result_method_sees_the_outputs_with_the_origins_of_what_the_run_read() {
    let mut w = World::new();
    w.start("r1");
    let taint = vec!["a".to_owned()];
    let view = w.r.machine.blob_view_with_outputs(&[out(1)], &taint, 10);
    let sources =
        |v: &crate::component::blobs::Blobs| v[&FileMark::fixture_id(1)].file.sources.clone();
    assert_eq!(sources(&view), taint);

    done_reading(&mut w, "r2", &["b"]);
    let view = w.r.machine.blob_view_with_outputs(&[out(1)], &taint, 10);
    assert_eq!(
        sources(&view),
        ["a", "b"],
        "the origins the record has stay"
    );
    let view = w.r.machine.blob_view_with_outputs(&[out(1)], &[], 10);
    assert_eq!(sources(&view), ["b"], "a received file is no run's own");
}

#[test]
fn a_signed_result_over_the_limit_is_refused() {
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &job_key(1));
    let mut entry = w.done("r1", &job_key(1));
    let report = entry.report.as_mut().unwrap();
    report.result = vec![0; calimero_app_host::MAX_COMPUTE_RESULT_BYTES + 1];
    entry.signature = Some(sign_report(&job_key(1), &DIGEST, report).unwrap());
    assert_eq!(
        why(&w.finish(entry)),
        "the result is over the limit of a run"
    );
    assert!(w.state("r1").is_active());
}

fn start_at(w: &mut World, run: &str, ts_ms: u64) {
    let mut cmd: ComponentCmd =
        crate::component::decode_entry(&super::call(w.last, None, Vec::new())).unwrap();
    if let ComponentCmd::Call(c) = &mut cmd {
        c.ts_ms = ts_ms;
        c.outcome.compute_starts = vec![started(run)];
    }
    assert!(!w.push(&cmd).conflict);
}

fn ids(records: &[RunRecord]) -> Vec<&str> {
    records.iter().map(|r| r.run.as_str()).collect()
}

#[test]
fn runs_page_newest_first_by_start_then_id_with_a_cursor_to_continue() {
    let mut w = World::new();
    for (run, ts) in [("a", 5), ("b", 9), ("c", 5), ("d", 7), ("e", 5)] {
        start_at(&mut w, run, ts);
    }
    finish_quickly(&mut w, "d");
    let m = &w.r.machine;
    let (first, next) = m.runs_page(2, None);
    assert_eq!(ids(&first), ["b", "d"]);
    assert_eq!(next, Some((7, "d".to_owned())));
    let (second, next) = m.runs_page(2, next.as_ref());
    assert_eq!(ids(&second), ["e", "c"], "equal starts by id, descending");
    let (last, next) = m.runs_page(2, next.as_ref());
    assert_eq!(ids(&last), ["a"]);
    assert_eq!(next, None, "no cursor on the last page");
    assert_eq!(
        m.runs_page(5, None).1,
        None,
        "a page that holds all has no cursor"
    );
}

const LOG: u8 = 0x77;

fn owner_cmd(w: &mut World, cmd: &ComponentCmd) -> Applied {
    w.last += 1;
    w.r.apply(w.last, &crate::component::encode_entry(cmd))
}

/// The `OutputRef` a job reports for `mark`.
pub(super) fn reported_as(mark: &FileMark) -> OutputRef {
    OutputRef {
        id: mark.id.clone(),
        size: mark.size,
        sha256: hex::encode(&mark.sha256.0),
        segments: mark.segments.clone(),
    }
}

/// A done final of `run` whose signed report names `log`, which the entry stores.
fn logged_final(w: &World, run: &str, k: &SigningKey, log: &FileMark) -> FinalEntry {
    let mut entry = w.done(run, k);
    let mut report = entry.report.take().unwrap();
    report.log = Some(reported_as(log));
    entry.signature = Some(sign_report(k, &DIGEST, &report).unwrap());
    entry.report = Some(report);
    entry.log = Some(log.clone());
    entry
}

fn log_blob(w: &World) -> Option<crate::component::blobs::BlobRecord> {
    let blobs = &w.r.machine.state.component.blobs.records;
    blobs.get(&FileMark::fixture_id(LOG)).cloned()
}

#[test]
fn a_log_a_final_stores_takes_the_origins_of_the_run() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let log = FileMark::fixture(LOG, 20);
    let mut entry = logged_final(&w, "r1", &k, &log);
    entry.origins.sources = vec!["a".to_owned()];
    assert!(!w.finish(entry).conflict);
    assert_eq!(log_blob(&w).unwrap().file.sources, ["a"]);
}

/// A final an earlier leader logged with a run log still replays: the log is kept as a sealed file
/// marked `log`, never as an output (which could be published) nor as a run input.
#[test]
fn a_final_stores_its_log_as_a_sealed_file_that_is_not_an_output_or_an_input() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let log = FileMark::fixture(LOG, 20);
    assert!(!w.finish(logged_final(&w, "r1", &k, &log)).conflict);
    let rec = w.record("r1");
    assert_eq!(rec.state, RunState::Done);
    let held = rec.log.as_ref().unwrap();
    assert_eq!((held.id.as_str(), held.size), (log.id.as_str(), 20));
    let seal = log_blob(&w).unwrap().file;
    assert!(seal.log && !seal.output);

    let mut input = started("r2");
    input.inputs[0].id = log.id.clone();
    let before = w.active();
    let _a = w.call(vec![input], &[]);
    assert_eq!(w.active(), before, "a log is not an input of a run");
}

#[test]
fn a_failed_final_keeps_the_log_and_a_final_may_leave_out_the_log_its_report_names() {
    let k = job_key(1);
    let log = FileMark::fixture(LOG, 20);
    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let mut failed = logged_final(&w, "r1", &k, &log);
    let mut rep = report("r1", 1, ReportStatus::Failed, Some(FailReason::Trap), &[]);
    rep.log = Some(reported_as(&log));
    failed.signature = Some(sign_report(&k, &DIGEST, &rep).unwrap());
    failed.report = Some(rep);
    failed.outputs.clear();
    failed.outcome = FinalOutcome::Failed {
        reason: FailedReason::Trap,
    };
    assert!(!w.finish(failed).conflict);
    assert_eq!(w.record("r1").state, RunState::Failed);
    assert!(w.record("r1").log.is_some());
    assert!(log_blob(&w).is_some());

    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &k);
    let mut entry = logged_final(&w, "r1", &k, &log);
    entry.log = None;
    assert!(!w.finish(entry).conflict);
    assert!(w.record("r1").log.is_none());
    assert!(log_blob(&w).is_none());
}

#[test]
fn a_log_must_be_the_reports() {
    let k = job_key(1);
    let log = FileMark::fixture(LOG, 20);
    let edits: [Refusal; 2] = [
        (
            "not in the report",
            "the log differs from the report",
            |e| {
                e.log = Some(FileMark::fixture(0x66, 20));
            },
        ),
        ("size", "the log differs from the report", |e| {
            e.log.as_mut().unwrap().size += 1
        }),
    ];
    for (name, reason, edit) in edits {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &k);
        let mut entry = logged_final(&w, "r1", &k, &log);
        edit(&mut entry);
        assert_eq!(why(&w.finish(entry)), reason, "{name}");
        assert_eq!(w.state("r1"), RunState::Running, "{name}");
        assert!(log_blob(&w).is_none(), "{name}");
    }
    let mut w = World::new();
    w.start("r1");
    let mut leader_final = leader(
        &w,
        "r1",
        FinalOutcome::Failed {
            reason: FailedReason::Refused,
        },
    );
    leader_final.attempt = 0;
    leader_final.log = Some(log);
    assert_eq!(
        why(&w.finish(leader_final)),
        "a leader outcome has no outputs"
    );
}

#[test]
fn a_runs_log_is_collected_with_its_run_record_and_not_before() {
    let k = job_key(1);
    let mut w = World::new();
    w.start("r000");
    let _a = w.assign("r000", &k);
    let log = FileMark::fixture(LOG, 20);
    assert!(!w.finish(logged_final(&w, "r000", &k, &log)).conflict);
    let refs = |w: &World| log_blob(w).map(|b| b.refs);
    assert_eq!(refs(&w), Some(1), "the record holds it");

    // Long past the idle time, with the record still kept.
    assert!(!touch(&mut w, 3 * BLOB_IDLE_MS, store_ref("a", INPUT)).conflict);
    assert!(
        held(&w.r).contains(&log.id),
        "forgotten while its record is kept"
    );

    feed_more(&mut w, 1, FINISHED_RUNS_KEPT);
    assert!(w.r.machine.run_record("r000").is_some());
    feed_more(&mut w, FINISHED_RUNS_KEPT, FINISHED_RUNS_KEPT + 1);
    assert_eq!(w.r.machine.run_record("r000"), None);
    assert_eq!(refs(&w), Some(0), "released with its record");
    assert!(held(&w.r).contains(&log.id), "kept the idle time after");
    assert!(
        !touch(
            &mut w,
            3 * BLOB_IDLE_MS + BLOB_IDLE_MS + 10,
            store_ref("b", INPUT)
        )
        .conflict
    );
    assert!(
        !held(&w.r).contains(&log.id),
        "collected after the idle time"
    );
}

#[test]
fn a_log_that_cannot_be_a_new_file_is_dropped_and_the_run_still_ends() {
    let k = job_key(1);
    let big = FileMark::fixture(LOG, MAX_RUN_LOG_BYTES as u64 + 1);
    let cases: [(&str, FileMark); 3] = [
        ("a file the app holds", FileMark::fixture(INPUT, 20)),
        ("an output of the same run", out(1)),
        ("over the cap", big),
    ];
    for (name, log) in cases {
        let mut w = World::new();
        w.start("r1");
        let _a = w.assign("r1", &k);
        let held_before = held(&w.r);
        let entry = logged_final(&w, "r1", &k, &log);
        let ended = w.finish(entry);
        assert!(
            !ended.conflict && ended.status == Status::Ok,
            "{name}: {ended:?}"
        );
        let rec = w.record("r1");
        assert_eq!(rec.state, RunState::Done, "{name}");
        assert!(rec.log.is_none(), "{name}");
        let seal =
            w.r.machine
                .state
                .component
                .blobs
                .records
                .get(&parse_hex32(&log.id).unwrap());
        assert!(seal.is_none_or(|r| !r.file.log), "{name}");
        assert!(held(&w.r).len() >= held_before.len(), "{name}");
    }
}

/// The owner's switch of the app's bytes egress and its egress log are rows of the group: a
/// restart reads them back, and the log keeps only its last `MAX_EGRESS_LOG` rows
/// ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)).
#[test]
fn the_egress_switch_and_log_survive_a_restart_and_the_log_stays_bounded() {
    let mut w = World::new();
    assert!(
        w.r.machine.bytes_egress(false).on_under().is_none(),
        "off by default"
    );
    let switch = ComponentCmd::BytesEgress {
        on: true,
        by: "account:alice".to_owned(),
        epoch: 0,
        ts_ms: 30,
    };
    assert_eq!(owner_cmd(&mut w, &switch).status, Status::Ok);
    let file = hex::encode([7; 32]);
    for n in 0..blobs::MAX_EGRESS_LOG as u64 + 5 {
        let egressed = ComponentCmd::Egressed {
            refs: vec![file.clone()],
            by: format!("account:carol{n}"),
            bytes: n + 1,
            ts_ms: 50 + n,
        };
        assert_eq!(owner_cmd(&mut w, &egressed).status, Status::Ok);
    }
    let bad = |refs: Vec<String>, by: &str| ComponentCmd::Egressed {
        refs,
        by: by.to_owned(),
        bytes: 1,
        ts_ms: 60,
    };
    for refs in [
        vec!["not a file".to_owned()],
        vec![],
        vec![file.clone(), file.clone()],
    ] {
        let refused = owner_cmd(&mut w, &bad(refs, "public"));
        assert_eq!(why(&refused), "not an egress of files");
    }
    let refused = owner_cmd(&mut w, &bad(vec![file], &"x".repeat(161)));
    assert_eq!(why(&refused), "not an egress of files");
    let before = w.r.machine.bytes_egress(true);
    calimero_log::Machine::restore(&mut w.r.machine, &[]).unwrap();
    let blobs::EgressState {
        switch,
        rows: log,
        totals,
        ..
    } = w.r.machine.bytes_egress(true);
    assert_eq!((switch.clone(), log.clone()), (before.switch, before.rows));
    assert!(switch.is_some_and(|s| s.on && s.by == "account:alice" && s.at_ms == 30));
    assert_eq!(log.len(), blobs::MAX_EGRESS_LOG);
    let streams = blobs::MAX_EGRESS_LOG as u64 + 5;
    assert_eq!(
        (totals.rows, totals.bytes),
        (streams, streams * (streams + 1) / 2),
        "the totals count the rows trimming dropped"
    );
    assert_eq!(
        (log[0].seq, log[0].bytes),
        (6, 6),
        "the oldest five dropped"
    );
    assert_eq!(
        log.last().map(|r| r.seq),
        Some(blobs::MAX_EGRESS_LOG as u64 + 5)
    );
}

/// A row of the export log the way its entry's route builds it: `refs` as named, `whole` for the
/// whole app's export.
fn export_cmd(refs: Vec<String>, whole: bool, by: &str, ts_ms: u64) -> ComponentCmd {
    ComponentCmd::Exported {
        ref_count: refs.len() as u64,
        refs,
        whole,
        by: by.to_owned(),
        bytes: 1,
        ts_ms,
    }
}

/// Many single-file exports push out the oldest single-file rows, never a whole-app export's, even
/// one of an app with no files, whose row names the state alone.
#[test]
fn single_file_exports_do_not_evict_a_whole_app_export_row() {
    let hex_of = |n: u8| hex::encode([n; 32]);
    for (name, named) in [
        ("with files", vec![hex_of(1), hex_of(2)]),
        ("with no files", vec![hex_of(1)]),
    ] {
        let mut w = World::new();
        let whole = export_cmd(named, true, "account:admin", 10);
        assert_eq!(owner_cmd(&mut w, &whole).status, Status::Ok);
        for n in 0..blobs::MAX_EGRESS_LOG as u64 + 5 {
            let one = export_cmd(vec![hex_of(3)], false, "account:bob", 20 + n);
            assert_eq!(owner_cmd(&mut w, &one).status, Status::Ok);
        }
        let log = w.r.machine.bytes_egress(true).export_rows;
        assert_eq!(log.len(), blobs::MAX_EGRESS_LOG, "{name}");
        assert_eq!(
            log[0].by, "account:admin",
            "{name}: the whole-app row stays"
        );
        assert_eq!(
            log[1].seq, 8,
            "{name}: the oldest single-file rows went first"
        );
        assert_eq!(
            log.last().map(|r| r.seq),
            Some(blobs::MAX_EGRESS_LOG as u64 + 6),
            "{name}"
        );
    }
}

/// A log full of whole-app rows still takes a single-file row: the oldest whole row goes, not the
/// row the same entry wrote.
#[test]
fn a_single_file_export_row_is_kept_when_the_log_is_full_of_whole_app_rows() {
    let mut w = World::new();
    let hex_of = |n: u8| hex::encode([n; 32]);
    for n in 0..blobs::MAX_EGRESS_LOG as u64 {
        let whole = export_cmd(vec![hex_of(1), hex_of(2)], true, "account:admin", 10 + n);
        assert_eq!(owner_cmd(&mut w, &whole).status, Status::Ok);
    }
    let one = export_cmd(vec![hex_of(3)], false, "account:bob", 5_000);
    assert_eq!(owner_cmd(&mut w, &one).status, Status::Ok);
    let log = w.r.machine.bytes_egress(true).export_rows;
    assert_eq!(log.len(), blobs::MAX_EGRESS_LOG);
    assert_eq!(log[0].seq, 2, "the oldest whole-app row went");
    assert_eq!(
        log.last().map(|r| (r.by.as_str(), r.whole)),
        Some(("account:bob", false)),
        "the new single-file row stays"
    );
}

/// Streams of one caller and files within a minute of the row's first fold into it; another
/// caller, other files or a later minute start a row.
#[test]
fn identical_streams_within_a_minute_fold_into_one_egress_row() {
    let mut w = World::new();
    let file = hex::encode([7; 32]);
    let other = hex::encode([8; 32]);
    let stream = |refs: &str, by: &str, ts_ms: u64| ComponentCmd::Egressed {
        refs: vec![refs.to_owned()],
        by: by.to_owned(),
        bytes: 10,
        ts_ms,
    };
    let at = 1_000;
    for cmd in [
        stream(&file, "account:carol", at),
        stream(&file, "account:carol", at + 5),
        stream(&file, "account:carol", at + blobs::EGRESS_FOLD_MS - 1),
        stream(&file, "account:dave", at + 6),
        stream(&other, "account:dave", at + 7),
        stream(&other, "account:dave", at + 8),
        stream(&other, "account:dave", at + 7 + blobs::EGRESS_FOLD_MS),
    ] {
        assert_eq!(owner_cmd(&mut w, &cmd).status, Status::Ok);
    }
    let state = w.r.machine.bytes_egress(true);
    let shape: Vec<_> = state
        .rows
        .iter()
        .map(|r| (r.seq, r.count, r.bytes))
        .collect();
    assert_eq!(shape, [(1, 3, 30), (2, 1, 10), (3, 2, 20), (4, 1, 10)]);
    assert_eq!((state.totals.rows, state.totals.bytes), (7, 70));
    calimero_log::Machine::restore(&mut w.r.machine, &[]).unwrap();
    assert_eq!(
        w.r.machine.bytes_egress(true).rows,
        state.rows,
        "a folded row is what a restore reads back"
    );
}

/// An export is a row of the export log, not the egress log: each keeps its own last
/// `MAX_EGRESS_LOG` rows and totals, and a restart reads both back.
#[test]
fn exports_are_logged_apart_from_egress_and_each_log_stays_bounded() {
    let mut w = World::new();
    let file = hex::encode([7; 32]);
    let egressed = ComponentCmd::Egressed {
        refs: vec![file.clone()],
        by: "account:carol".to_owned(),
        bytes: 3,
        ts_ms: 50,
    };
    assert_eq!(owner_cmd(&mut w, &egressed).status, Status::Ok);
    let streams = blobs::MAX_EGRESS_LOG as u64 + 5;
    for n in 0..streams {
        let exported = ComponentCmd::Exported {
            refs: vec![file.clone()],
            ref_count: 0,
            whole: false,
            by: "account:bob".to_owned(),
            bytes: n + 1,
            ts_ms: 60 + n,
        };
        assert_eq!(owner_cmd(&mut w, &exported).status, Status::Ok);
    }
    let bad = ComponentCmd::Exported {
        refs: vec![],
        ref_count: 0,
        whole: false,
        by: "account:bob".to_owned(),
        bytes: 1,
        ts_ms: 9_000,
    };
    assert_eq!(why(&owner_cmd(&mut w, &bad)), "not an export of files");
    calimero_log::Machine::restore(&mut w.r.machine, &[]).unwrap();
    let state = w.r.machine.bytes_egress(true);
    assert_eq!(state.rows.len(), 1, "the egress log keeps no export");
    assert_eq!((state.totals.rows, state.totals.bytes), (1, 3));
    assert_eq!(state.export_rows.len(), blobs::MAX_EGRESS_LOG);
    assert_eq!(
        (state.export_totals.rows, state.export_totals.bytes),
        (streams, streams * (streams + 1) / 2)
    );
    assert_eq!(state.export_rows[0].seq, 6, "the oldest five dropped");
}

/// A stream names more files than a row keeps: the row keeps the first ones and counts all.
#[test]
fn an_egress_row_keeps_the_first_refs_and_counts_them_all() {
    let mut w = World::new();
    let refs: Vec<String> = (0..blobs::MAX_EGRESS_ROW_REFS as u8 + 4)
        .map(|n| hex::encode([n; 32]))
        .collect();
    let egressed = ComponentCmd::Egressed {
        refs: refs.clone(),
        by: "key:k".to_owned(),
        bytes: 9,
        ts_ms: 40,
    };
    assert_eq!(owner_cmd(&mut w, &egressed).status, Status::Ok);
    let log = w.r.machine.bytes_egress(true).rows;
    assert_eq!(log[0].refs, refs[..blobs::MAX_EGRESS_ROW_REFS]);
    assert_eq!(log[0].ref_count, refs.len() as u64);
}

/// An export of more files than its entry names counts them all in its row.
#[test]
fn an_export_row_counts_the_files_its_entry_does_not_name() {
    let mut w = World::new();
    let exported = ComponentCmd::Exported {
        refs: vec![hex::encode([1; 32])],
        ref_count: 100_000,
        whole: false,
        by: "account:a".to_owned(),
        bytes: 9,
        ts_ms: 40,
    };
    assert_eq!(owner_cmd(&mut w, &exported).status, Status::Ok);
    let log = w.r.machine.bytes_egress(true).export_rows;
    assert_eq!((log[0].refs.len(), log[0].ref_count), (1, 100_000));
}

/// What the collect queue gives back for run `run` itself, past its files.
fn run_dropped(w: &World, run: &str) -> u64 {
    let queued = &w.r.machine.state.component.head.collect_files;
    queued
        .get(&format!("run-drop:{run}"))
        .copied()
        .unwrap_or_default()
}

/// Ends app run `run` done with output `out(1)`, its leader having charged `charged` for it.
fn done_charged(w: &mut World, run: &str, charged: u64) {
    w.start(run);
    let _a = w.assign(run, &job_key(1));
    let mut entry = w.done(run, &job_key(1));
    entry.charged = charged;
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
}

#[test]
fn an_output_two_app_runs_both_charged_for_is_kept_once_and_the_other_charge_given_back() {
    let mut w = World::new();
    let size = out(1).size;
    done_charged(&mut w, "r1", size);
    done_charged(&mut w, "r2", size);
    assert_eq!((run_dropped(&w, "r1"), run_dropped(&w, "r2")), (0, size));
    done_charged(&mut w, "r3", 0);
    assert_eq!(
        run_dropped(&w, "r3"),
        0,
        "staged once the app held the bytes: never charged, nothing back"
    );
}

#[test]
fn a_join_refuses_an_input_an_active_run_pins() {
    let mut w = World::new();
    w.start("r1");
    let b = &w.r.machine.state.component.blobs.records;
    assert_eq!(b[&FileMark::fixture_id(INPUT)].refs, 1, "the run pins it");
    let big = FileMark {
        size: SEGMENT_BYTES as u64,
        ..mark(2)
    };
    let made = file_call(w.last, 1, Status::Ok, vec![big], vec![]);
    let _ = w.push_bytes(&made);
    let join = join_call(w.last, 2, &[2, INPUT]);
    let a = w.push_bytes(&join);
    assert!(a.conflict, "{a:?}");
    let b = &w.r.machine.state.component.blobs.records;
    assert!(
        b.contains_key(&FileMark::fixture_id(INPUT)),
        "an active run's input was consumed by a join"
    );
}

#[test]
fn a_join_of_content_the_app_already_holds_gives_the_parts_charge_back() {
    let mut w = World::new();
    let made = file_call(w.last, 1, Status::Ok, part_marks(&[1, 2]), vec![]);
    let _ = w.push_bytes(&made);
    let (_, joined) = joined_mark(&[1, 2]);
    let _ = w.push(&ComponentCmd::File {
        mark: joined,
        ts_ms: 2,
        key: None,
        uploader: None,
    });
    let a = w.push_bytes(&join_call(w.last, 3, &[1, 2]));
    assert!(!a.conflict, "{a:?}");
    let (jid, _) = joined_mark(&[1, 2]);
    let records = &w.r.machine.state.component.blobs.records;
    assert!(records.contains_key(&jid) && !records.contains_key(&FileMark::fixture_id(1)));
    let head = &w.r.machine.state.component.head;
    assert_eq!(
        head.collect_files.values().sum::<u64>(),
        SEGMENT_BYTES as u64 + 5,
        "both parts' charges"
    );
    assert_eq!(queued(&w.r), sorted(vec![fid(1), fid(2)]));
}

#[test]
fn a_join_whose_mark_is_not_its_parts_is_refused() {
    let forge = |edit: &dyn Fn(&mut FileMark)| {
        let mut w = World::new();
        let made = file_call(w.last, 1, Status::Ok, part_marks(&[1, 2]), vec![]);
        let _ = w.push_bytes(&made);
        let (_, mut forged) = joined_mark(&[1, 2]);
        edit(&mut forged);
        let mut cmd: ComponentCmd = decode_entry(&join_call(w.last, 2, &[1, 2])).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.outcome.joins[0].id = forged.id.clone();
            c.outcome.files = vec![forged];
        }
        let before = held(&w.r);
        let a = w.push_bytes(&encode_entry(&cmd));
        (a.conflict, held(&w.r) == before)
    };
    let (c, h) = forge(&|m| m.segments.reverse());
    assert!(c && h, "segments out of order");
    let (c, h) = forge(&|m| m.size += 1);
    assert!(c && h, "a size that is not the sum");
    let (c, h) = forge(&|m| m.segments = vec!["07".repeat(32)]);
    assert!(c && h, "segments the parts do not list");
}

fn two_joins(base: u64, a: &[u8], b: &[u8]) -> Vec<u8> {
    let ((ida, ma), (idb, mb)) = (joined_mark(a), joined_mark(b));
    let diff = vec![store_blob("ka", ida), store_blob("kb", idb)];
    let mut cmd: ComponentCmd = decode_entry(&call(base, None, diff)).unwrap();
    if let ComponentCmd::Call(c) = &mut cmd {
        c.ts_ms = 5;
        let of = |m: &FileMark, parts: &[u8]| JoinMark {
            id: m.id.clone(),
            parts: parts.iter().map(|n| fid(*n)).collect(),
        };
        c.outcome.joins = vec![of(&mb, b), of(&ma, a)];
        c.outcome.files = vec![mb, ma];
    }
    encode_entry(&cmd)
}

#[test]
fn two_joins_sharing_a_part_are_refused_whether_their_files_are_new_or_held() {
    for held_already in [false, true] {
        let mut w = World::new();
        let marks = [part_marks(&[1, 2]), vec![mark(3)]].concat();
        let _ = w.push_bytes(&file_call(w.last, 1, Status::Ok, marks, vec![]));
        if held_already {
            let (_, mark) = joined_mark(&[1, 3]);
            let _ = w.push(&ComponentCmd::File {
                mark,
                ts_ms: 2,
                key: None,
                uploader: None,
            });
        }
        let before = held(&w.r);
        let a = w.push_bytes(&two_joins(w.last, &[1, 2], &[1, 3]));
        assert!(a.conflict, "held already: {held_already}: {a:?}");
        assert_eq!(held(&w.r), before);
        assert!(queued(&w.r).is_empty(), "nothing refunded");
    }
}

#[test]
fn a_ref_moved_or_kept_in_the_join_calls_own_diff_still_pins_the_part() {
    for extra in [
        vec![remove("a"), store_ref("a", 1)],
        vec![remove("a"), store_ref("b", 1)],
        vec![store_ref("b", 1), remove("a")],
    ] {
        let mut w = World::new();
        let made = file_call(
            w.last,
            1,
            Status::Ok,
            part_marks(&[1, 2]),
            vec![store_ref("a", 1)],
        );
        let _ = w.push_bytes(&made);
        let a = w.push_bytes(&join_call_with(w.last, 2, &[1, 2], extra));
        assert!(a.conflict, "{a:?}");
    }
}

#[test]
fn a_join_after_its_ref_is_removed_in_the_same_call_is_allowed() {
    let mut w = World::new();
    let made = file_call(
        w.last,
        1,
        Status::Ok,
        part_marks(&[1, 2]),
        vec![store_ref("a", 1)],
    );
    let _ = w.push_bytes(&made);
    let a = w.push_bytes(&join_call_with(w.last, 2, &[1, 2], vec![remove("a")]));
    assert!(!a.conflict, "{a:?}");
    let records = &w.r.machine.state.component.blobs.records;
    assert!(!records.contains_key(&FileMark::fixture_id(1)));
}

#[test]
fn a_join_of_an_input_a_run_started_in_the_same_call_is_refused() {
    let mut w = World::new();
    let made = file_call(w.last, 1, Status::Ok, part_marks(&[1, 2]), vec![]);
    let _ = w.push_bytes(&made);
    let mut cmd: ComponentCmd = decode_entry(&join_call(w.last, 2, &[1, 2])).unwrap();
    if let ComponentCmd::Call(c) = &mut cmd {
        let mut s = started("rj");
        s.inputs[0].id = fid(1);
        c.outcome.compute_starts = vec![s];
    }
    let before = held(&w.r);
    let a = w.push_bytes(&encode_entry(&cmd));
    assert!(a.conflict, "{a:?}");
    assert!(w.r.machine.run_record("rj").is_none());
    assert_eq!(held(&w.r), before, "the part stays");
}

#[test]
fn a_join_with_no_parts_or_a_part_that_is_not_whole_segments_is_refused() {
    let mut w = World::new();
    let a = w.push_bytes(&join_call(w.last, 2, &[]));
    assert!(a.conflict, "no parts: {a:?}");
    let made = file_call(w.last, 1, Status::Ok, vec![mark(1), mark(2)], vec![]);
    let _ = w.push_bytes(&made);
    let a = w.push_bytes(&join_call(w.last, 3, &[1, 2]));
    assert!(a.conflict, "a non-final part of 5 bytes: {a:?}");
}

#[test]
fn a_join_of_a_part_an_xcall_of_the_same_call_carries_is_refused() {
    let mut w = World::new();
    let made = file_call(w.last, 1, Status::Ok, part_marks(&[1, 2]), vec![]);
    let _ = w.push_bytes(&made);
    let mut cmd: ComponentCmd = decode_entry(&join_call(w.last, 2, &[1, 2])).unwrap();
    if let ComponentCmd::Call(c) = &mut cmd {
        c.outcome.xcalls = vec![crate::component::xcall::XcallOut {
            app: "b".into(),
            method: "m".into(),
            args: serde_json::Value::Null,
            on_behalf_of: None,
            declared: None,
            budget: None,
            refs: vec![fid(1)],
        }];
    }
    let before = held(&w.r);
    let a = w.push_bytes(&encode_entry(&cmd));
    assert!(a.conflict, "{a:?}");
    assert_eq!(held(&w.r), before, "nothing written");
    assert!(w.r.machine.outgoing(0).is_none());
}
