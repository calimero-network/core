//! Run receipts: signed by an attested node once a run finishes, refused while a replica
//! is behind or for another run, and never read by a stranger.

use super::*;

/// What the customer checks: the receipt is signed by an attested node, every step's run has a
/// proof, and the outputs the run view lists are the ones the receipt names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_finished_run_has_a_receipt_signed_by_an_attested_node() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");

    let answer = rig.alice.pipeline_receipt(&rig.app, &run).await.unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, &run, &answer)
        .await
        .unwrap();
    assert_eq!(
        (receipt.app.as_str(), receipt.run.as_str()),
        (rig.app.as_str(), run.as_str())
    );
    assert_eq!(receipt.state, "succeeded");
    assert_eq!(receipt.pipeline, "chain");
    assert_eq!(receipt.release, "1.0.0");
    assert_eq!(receipt.modules["self"], sha256_hex(&rig.compute));
    assert_eq!(receipt.inputs["docs"].len(), 1);
    assert_eq!(receipt.inputs["docs"][0].id, file);
    assert_eq!(
        receipt.inputs["docs"][0].size,
        u64::try_from(INPUT_LEN).unwrap()
    );

    let hex64 = |s: &Option<String>| {
        s.as_ref()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    for step in ["a", "b", "c"] {
        let runs = &receipt.steps[step].runs;
        assert_eq!(runs.len(), 1, "{step}");
        let calimero_client::receipt::RunEntry::Ran(proof) = &runs[0] else {
            panic!("step {step} ran");
        };
        assert!(
            hex64(&proof.job_key) && hex64(&proof.assignment_digest),
            "{proof:?}"
        );
        assert!(hex64(&proof.report_sha256), "{proof:?}");
        assert_eq!(proof.outcome, "done");
        assert_eq!(proof.run, step_run(&done, step));
        let listed: Vec<(String, u64, String)> = done["steps"][step]["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                (
                    o["id"].as_str().unwrap().to_owned(),
                    o["size"].as_u64().unwrap(),
                    o["sha256"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let named: Vec<(String, u64, String)> = proof
            .outputs
            .iter()
            .map(|o| (o.id.clone(), o.size, o.sha256.clone()))
            .collect();
        assert_eq!(named, listed, "step {step}");
    }

    // A downloaded output hashes to what the receipt names.
    let calimero_client::receipt::RunEntry::Ran(b) = &receipt.steps["b"].runs[0] else {
        panic!("b ran");
    };
    let bytes = rig
        .alice
        .export_file(&rig.app, &b.outputs[0].id)
        .await
        .unwrap();
    assert_eq!(sha256_hex(&bytes), b.outputs[0].sha256);

    // Each job report is signed by a job key the receipt carries the job node's attestation of.
    assert_eq!(receipt.version, 2);
    for step in ["a", "b", "c"] {
        let calimero_client::receipt::RunEntry::Ran(proof) = &receipt.steps[step].runs[0] else {
            panic!("step {step} ran");
        };
        assert!(proof.job.is_some(), "{proof:?}");
        let key = proof.job_key.as_deref().unwrap();
        let doc = &receipt.job_attestations[key];
        assert_eq!(
            (doc.job_key.as_deref(), Some(doc.node)),
            (Some(key), proof.node)
        );
        assert_eq!(
            doc.cluster_identity.as_deref(),
            Some(receipt.cluster.as_str())
        );
    }

    // The chain ran on one job node: only the first step's attempt carried its attestation, and
    // the later ones found it already kept for this pipeline run.
    let carried: Vec<bool> = ["a", "b", "c"]
        .iter()
        .map(|s| {
            rig.record(&step_run(&done, s)).attempts[0]
                .job_attestation
                .is_some()
        })
        .collect();
    assert_eq!(carried, [true, false, false]);

    // A version this node does not know is refused, a value past u32 included.
    for version in [3, 99, 1 << 40] {
        let e = rig
            .alice
            .apps()
            .pipeline_receipt_receipt(&rig.app, &run, Some(version))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("BAD_VERSION"), "{version}: {e}");
    }

    // Unasked, the node answers the signed receipt without job evidence, which is no proof of
    // what the jobs did. Asked with both signatures, as `pipeline_receipt` asks, so the version
    // is what refuses it: a replica with a hybrid key ships it only when asked.
    let plain: calimero_client::receipt::ReceiptAnswer = serde_json::from_value(
        rig.alice
            .transport()
            .json(
                Request::new(
                    Method::GET,
                    format!("apps/{}/pipeline-runs/{run}/receipt", rig.app),
                )
                .header(
                    reqwest::header::HeaderName::from_static(
                        calimero_client::attest::SIGNATURES_HEADER,
                    ),
                    reqwest::header::HeaderValue::from_static(calimero_identity::hybrid::SCHEME),
                ),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(plain.receipt["version"], 1);
    assert!(
        plain.receipt.get("jobAttestations").is_none(),
        "{}",
        plain.receipt
    );
    assert!(plain.receipt["steps"]["a"]["runs"][0].get("job").is_none());
    let e = rig
        .alice
        .verify_receipt(&rig.app, &run, &plain)
        .await
        .expect_err("a receipt without job evidence passed");
    assert!(e.to_string().contains("version 1"), "{e}");

    // Another node's key, or an edited receipt, does not verify.
    let mut forged = answer.clone();
    forged.receipt["state"] = json!("failed");
    assert!(rig
        .alice
        .verify_receipt(&rig.app, &run, &forged)
        .await
        .is_err());
}

/// While a replica runs an older release the leader records no job attestation (that replica
/// would drop it), so the run's receipt carries none and is refused, never passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_assigned_while_a_replica_is_behind_has_a_receipt_that_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    for n in rig.c.nodes.iter().flatten() {
        n.node.set_replica_behind(true);
    }
    let file = rig.upload(b"one input").await;
    let run = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let answer = rig.alice.pipeline_receipt(&rig.app, &run).await.unwrap();
    assert!(
        answer.receipt.get("jobAttestations").is_none(),
        "{}",
        answer.receipt
    );
    let e = rig
        .alice
        .verify_receipt(&rig.app, &run, &answer)
        .await
        .expect_err("a receipt without its job's attestation passed");
    assert!(e.to_string().contains("no attestation"), "{e}");
}

/// A pipeline run that has not ended answers `RUN_NOT_ENDED` for its receipt, never a partial one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_running_run_has_no_receipt_yet() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let e = rig
        .alice
        .pipeline_receipt(&rig.app, &run)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("RUN_NOT_ENDED"), "{e}");
    rig.until("step a is assigned", async || {
        let v = rig.run(&run).await;
        v["steps"]["a"]["runs"]
            .as_array()
            .and_then(|r| r.first())
            .and_then(Value::as_str)
            .is_some_and(|id| !rig.record(id).attempts.is_empty())
    })
    .await;
    let _c = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    let _done = rig.ended(&run).await;
    let answer = rig.alice.pipeline_receipt(&rig.app, &run).await.unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, &run, &answer)
        .await
        .unwrap();
    assert_eq!(receipt.state, "cancelled");
    let calimero_client::receipt::RunEntry::Ran(a) = &receipt.steps["a"].runs[0] else {
        panic!("a ran");
    };
    assert!(
        ["cancelled", "failed:cancelled"].contains(&a.outcome.as_str()),
        "{a:?}"
    );
}

/// An item answered from the step cache has no step-run proof: its receipt marks it cached, with its
/// cache key, rather than leaving it out or naming a proof that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_with_cached_items_marks_them_cached_in_its_receipt() {
    use calimero_client::receipt::RunEntry;
    let rig = Rig::start(&[JOB_A]).await;
    let files = rig
        .uploads(&["item one".to_owned(), "item two".to_owned()])
        .await;
    let first = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let _first = rig.ended(&first).await;
    let again = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let again = rig.ended(&again).await;
    assert!(cached(&again, "each"), "{again}");

    let again_id = again["id"].as_str().unwrap();
    let answer = rig
        .alice
        .pipeline_receipt(&rig.app, again_id)
        .await
        .unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, again_id, &answer)
        .await
        .unwrap();
    let runs = &receipt.steps["each"].runs;
    assert_eq!(runs.len(), 2, "{runs:?}");
    for (i, r) in runs.iter().enumerate() {
        match r {
            RunEntry::Cached(c) => {
                assert_eq!((c.index, c.cached), (u32::try_from(i).unwrap(), true));
                assert_eq!(c.cache_key.len(), 64);
            }
            RunEntry::Ran(p) => panic!("item {i} ran: {p:?}"),
        }
    }
    let first_answer = rig.alice.pipeline_receipt(&rig.app, &first).await.unwrap();
    let first_receipt = rig
        .alice
        .verify_receipt(&rig.app, &first, &first_answer)
        .await
        .unwrap();
    assert!(
        first_receipt.steps["each"]
            .runs
            .iter()
            .all(|r| matches!(r, RunEntry::Ran(_))),
        "the first run ran its items"
    );
}

/// A node could answer one run's receipt for another: both are signed by an attested replica of
/// the app, so only the run the receipt names tells them apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_runs_receipt_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"one input").await;
    let first = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let _first = rig.ended(&first).await;
    let second = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let _second = rig.ended(&second).await;

    let first_answer = rig.alice.pipeline_receipt(&rig.app, &first).await.unwrap();
    let e = rig
        .alice
        .verify_receipt(&rig.app, &second, &first_answer)
        .await
        .expect_err("a receipt of the first run passed as the second's");
    assert!(
        e.to_string()
            .contains(&format!("is for run {first}, not {second}")),
        "{e}"
    );
    let ok = rig
        .alice
        .verify_receipt(&rig.app, &first, &first_answer)
        .await;
    assert!(ok.is_ok(), "{ok:?}");
}

/// A pipeline run's receipt is only for those who handle the app's files, even on an app an `anyone`
/// grant opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stranger_cannot_read_a_receipt() {
    let rig = Rig::start(&[JOB_A]).await;
    let public = rig
        .alice
        .apps().create(typed(json!({ "name": "open", "package": "com.test.job", "version": "1.0.0", "grants": [{ "kind": "anyone" }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let doc = rig
        .alice
        .upload_bytes(&public, b"private".to_vec())
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = rig
        .alice
        .start_pipeline_run(&public, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _c = rig.alice.cancel_pipeline_run(&public, &run).await.unwrap();
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let e = bob.pipeline_receipt(&public, &run).await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
}
