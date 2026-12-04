//! Retries: rerunning only the failed items with raised limits, automatic retries and
//! what is not retried, and the release a retry keeps.

use super::*;

const CHAIN_V2: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: chain
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs] }
  b: { method: digest, inputs: [a.outputs] }
  c: { method: echo, args: { value: b.result } }
  d: { method: echo, needs: [c] }
";

/// The compute runs a pipeline run made, by item index.
pub(super) fn runs_of(rig: &Rig, run: &str) -> Vec<(u32, RunRecord)> {
    let mut runs: Vec<(u32, RunRecord)> = rig
        .all_records()
        .into_iter()
        .filter_map(|r| {
            let link = r.pipeline.clone()?;
            (link.run == run).then_some((link.index, r))
        })
        .collect();
    runs.sort_by_key(|(i, _)| *i);
    runs
}

/// A retry with raised limits reruns only the items that failed: the done ones hit the step cache,
/// whose key leaves the limits out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_with_raised_limits_reruns_only_the_failed_items() {
    let rig = Rig::start(&[JOB_A]).await;
    let mut files = Vec::new();
    for i in 0..4 {
        files.push(rig.upload(format!("small {i}").as_bytes()).await);
    }
    for i in 1..=2u8 {
        files.push(rig.upload(&vec![i; 1024 * 1024]).await);
    }
    // 50M of fuel is plenty for a few bytes and short of a mebibyte (about 100M).
    let first = rig
        .start_run("raise", json!({ "docs": files }), json!({}))
        .await;
    let done = rig.ended(&first).await;
    assert_eq!(done["state"], "succeededWithFailures", "{done}");
    assert_eq!(done["steps"]["each"]["failedItems"], 2, "{done}");
    let made = runs_of(&rig, &first);
    assert_eq!(made.len(), 6);
    let failed: Vec<u32> = made
        .iter()
        .filter(|(_, r)| {
            matches!(
                r.final_.as_ref().map(|f| f.outcome),
                Some(FinalOutcome::Failed { .. })
            )
        })
        .map(|(i, _)| *i)
        .collect();
    assert_eq!(failed, [4, 5]);

    let retried = rig
        .alice
        .retry_pipeline_run(
            &rig.app,
            &first,
            json!({ "limits": { "each": { "fuel": 400_000_000u64 } } }),
        )
        .await
        .unwrap();
    assert_eq!(retried["retryOf"], json!(first));
    let second = retried["run"].as_str().unwrap().to_owned();
    let done = rig.ended(&second).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["retryOf"], json!(first), "{done}");
    assert_eq!(done["steps"]["each"]["cachedItems"], 4, "{done}");
    let again: Vec<u32> = runs_of(&rig, &second).iter().map(|(i, _)| *i).collect();
    assert_eq!(again, [4, 5], "only the failed items ran again");
    assert_eq!(
        done["steps"]["each"]["outputs"].as_array().unwrap().len(),
        6
    );
}

/// A failed run is retried long after it ended: its record still holds its inputs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_failed_run_is_retried_after_an_unreferenced_file_would_expire() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![7u8; 1024 * 1024]).await;
    let first = rig
        .start_run("strict", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&first).await;
    assert_eq!(done["state"], "failed", "{done}");

    rig.c
        .advance_all(i64::try_from(BLOB_IDLE_MS).unwrap() + 1000);
    // Any later entry expires what nothing refers to.
    let _other = rig.upload(b"a later file").await;
    let retried = rig
        .alice
        .retry_pipeline_run(
            &rig.app,
            &first,
            json!({ "limits": { "a": { "fuel": 400_000_000u64 } } }),
        )
        .await
        .unwrap();
    let done = rig.ended(retried["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
}

/// Running out of fuel is deterministic: the item fails after one attempt instead of being retried
/// as a lost attempt on another job node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fuel_failure_is_not_retried_automatically() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![3u8; 1024 * 1024]).await;
    let run = rig
        .start_run("strict", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "failed", "{done}");
    let record = rig.record(&step_run(&done, "a"));
    assert_eq!(record.attempts.len(), 1, "one attempt");
    assert_eq!(
        record.final_.as_ref().map(|f| f.outcome),
        Some(FinalOutcome::Failed {
            reason: FailedReason::Fuel
        })
    );
    assert_eq!(runs_of(&rig, &run).len(), 1, "and no second run");
}

/// Stops the job node of each of the first `n` attempts of `item`, once it is assigned. The
/// stopped node's silence is a loss after 3 s here, not the 20 s a cluster waits.
async fn lose_attempts(rig: &mut Rig, item: &str, n: usize) {
    for live in rig.c.nodes.iter().flatten() {
        live.node.set_compute_limits(ComputeLimits {
            lost_after: Duration::from_secs(3),
            ..test_limits()
        });
    }
    for i in 0..n {
        rig.until("an attempt is assigned", async || {
            let records = rig.all_records();
            records
                .iter()
                .any(|r| r.run == item && r.attempts.len() > i)
        })
        .await;
        let node = rig.record(item).attempts[i].node;
        let at = rig.jobs.iter().position(|j| j.id == node).unwrap();
        rig.jobs.remove(at).running.stop().await;
    }
}

/// The figures of a run's `usageSoFar`.
fn so_far(done: &Value) -> (u64, u64) {
    let figure = |k: &str| done["usageSoFar"][k].as_str().unwrap().parse().unwrap();
    (figure("fuel"), figure("wallMs"))
}

/// An item whose job node goes silent is lost and runs again on another job node, as one run of the
/// item. The lost attempt is charged its granted fuel and the wall time it sat there, the second
/// what it used.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_item_is_retried_and_both_attempts_are_charged() {
    let mut rig = Rig::start(&[JOB_A, JOB_B]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let body = json!({ "inputs": { "docs": [file] }, "maxUsage": ample_usage() });
    let started = rig
        .alice
        .start_pipeline_run_with(&rig.app, "metered", body)
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap().to_owned();
    let item = format!("{run}.a.0");
    lose_attempts(&mut rig, &item, 1).await;
    let first = rig.record(&item).attempts[0].node;

    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let record = rig.record(&item);
    assert_eq!(
        record.attempts.len(),
        2,
        "a second attempt on the other node"
    );
    assert_ne!(record.attempts[1].node, first);
    assert_eq!(runs_of(&rig, &run).len(), 1, "one run for the item");
    let usage = record.final_.as_ref().unwrap().usage;
    assert!(usage.fuel > 0 && usage.cpu_micros > 0);
    let (fuel, wall_ms) = so_far(&done);
    assert_eq!(fuel, record.caps.fuel + usage.fuel, "{done}");
    // The lost attempt waited 3 s for nothing, and the budget counts it.
    assert!(wall_ms >= 3_000, "{wall_ms} ms: {done}");
    assert!(
        wall_ms <= 2 * u64::from(record.caps.wall_secs) * 1000,
        "{done}"
    );
}

/// Attempts that were lost after waiting, and the third that ran, are all charged; the run never
/// uses more than its budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_lost_attempts_and_the_one_that_ran_are_charged_within_the_budget() {
    let mut rig = Rig::start(&[JOB_A, JOB_A + 1, JOB_A + 2]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    // Three grants of 20 billion fuel fit, with some to spare.
    let budget = 7 * CHECK_FUEL / 2;
    let body =
        json!({ "inputs": { "docs": [file] }, "maxUsage": max_usage(budget, AMPLE_WALL_MS) });
    let started = rig
        .alice
        .start_pipeline_run_with(&rig.app, "metered", body)
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap().to_owned();
    let item = format!("{run}.a.0");
    lose_attempts(&mut rig, &item, 2).await;

    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let record = rig.record(&item);
    assert_eq!(record.attempts.len(), 3, "{done}");
    let usage = record.final_.as_ref().unwrap().usage;
    let (fuel, wall_ms) = so_far(&done);
    assert_eq!(fuel, 2 * record.caps.fuel + usage.fuel, "{done}");
    assert!(fuel <= budget, "{fuel} of {budget}: {done}");
    assert!(wall_ms >= 6_000, "two attempts waited 3 s each: {done}");
}

/// A budget waits for the cluster version that carries it: the route says so, and a leader that
/// is handed an entry with one anyway logs nothing and answers why.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_usage_budget_waits_for_the_cluster_version() {
    use calimero_node::component::{PipelineStartEntry, Units, UsageCap, BUDGET_NOT_ACTIVE};
    use calimero_node::node::CallRequest;
    use calimero_node::types::Caller;
    let rig = Rig::start_with(&[], |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let e = start_budgeted(
        &rig.alice,
        &rig,
        "slow",
        json!({ "maxUsage": ample_usage() }),
    )
    .await;
    let e = e.unwrap_err();
    assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    assert!(
        e.to_string()
            .contains("pipelineUsageBudget needs cluster version 1.0.0-rc.41"),
        "{e}"
    );

    let entry = PipelineStartEntry {
        id: "early1".into(),
        pipeline: "slow".into(),
        version: "1.0.0".into(),
        hash: "ab".repeat(32),
        compute_bundle: sha256_hex(&rig.compute),
        modules: Default::default(),
        owner: "alice".into(),
        steps: vec!["a".into(), "b".into()],
        inputs: Default::default(),
        params: Default::default(),
        caller: Caller::System,
        payer: "account:alice".into(),
        fail_fast: false,
        cost: None,
        usage: Some(UsageCap {
            max_usage: Units {
                fuel: 1_000,
                wall_ms: 1_000,
            },
            worst_case: Units::default(),
        }),
        retry_of: None,
        limits: Default::default(),
        key: None,
        secret_params: Default::default(),
        final_steps: None,
        retention: None,
        run_scope: None,
        own_uploads: false,
        ts_ms: 0,
    };
    let req = CallRequest::host(
        rig.app.clone(),
        "__pipeline_start",
        serde_json::to_value(&entry).unwrap(),
        Caller::System,
    );
    let a = rig.leader().call(&req).await.unwrap();
    assert_eq!(a.error, json!(BUDGET_NOT_ACTIVE), "{a:?}");
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
}

/// A retry the budget could not hold would take the run past it: the run ends timed out instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_attempt_is_not_retried_when_the_budget_cannot_hold_another() {
    let mut rig = Rig::start(&[JOB_A, JOB_B]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let budget = 3 * CHECK_FUEL / 2;
    let body =
        json!({ "inputs": { "docs": [file] }, "maxUsage": max_usage(budget, AMPLE_WALL_MS) });
    let started = rig
        .alice
        .start_pipeline_run_with(&rig.app, "metered", body)
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap().to_owned();
    let item = format!("{run}.a.0");
    lose_attempts(&mut rig, &item, 1).await;

    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["steps"]["a"]["reason"], "timeout", "{done}");
    let record = rig.record(&item);
    assert_eq!(record.attempts.len(), 1, "no second attempt: {done}");
    let (fuel, _) = so_far(&done);
    assert_eq!(fuel, record.caps.fuel, "the lost attempt's grant: {done}");
    assert!(fuel <= budget, "{done}");
}

/// A retry of a run that has not ended is refused `409 STILL_RUNNING`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn retrying_a_running_run_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let err = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("STILL_RUNNING"), "{err}");
    assert!(matches!(
        err,
        calimero_client::Error::Api { status: 409, .. }
    ));
    let _ok = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    let _ended = rig.ended(&run).await;
    let err = rig
        .alice
        .retry_pipeline_run(&rig.app, "nope", json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, calimero_client::Error::Api { status: 404, .. }),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn limits_a_retry_may_not_take_are_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![3u8; 1024 * 1024]).await;
    let run = rig
        .start_run("strict", json!({ "docs": [file] }), json!({}))
        .await;
    let _done = rig.ended(&run).await;
    for (limits, code) in [
        (
            json!({ "a": { "fuel": 20_000_000_001u64 } }),
            "LIMIT_EXCEEDS_CAP",
        ),
        (json!({ "a": { "wallSecs": 61 } }), "LIMIT_EXCEEDS_CAP"),
        (json!({ "zz": { "fuel": 1 } }), "BAD_LIMITS"),
        (json!({ "a": { "fuel": 0 } }), "BAD_LIMITS"),
    ] {
        let err = rig
            .alice
            .retry_pipeline_run(&rig.app, &run, json!({ "limits": limits }))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some(code), "{limits}: {err}");
        assert!(matches!(
            err,
            calimero_client::Error::Api { status: 400, .. }
        ));
    }
    assert_eq!(
        rig.alice.pipeline_runs(&rig.app).await.unwrap()["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// A retry runs the pipeline of the original run's release, not the one the app was upgraded to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_keeps_the_original_release_after_an_upgrade() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; 4096]).await;
    let first = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let original = rig.ended(&first).await;
    assert_eq!(original["state"], "succeeded", "{original}");

    let pipelines = [("pipelines/chain.yaml", CHAIN_V2)];
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let mpk = mpk_with_pipelines(
        "com.test.job",
        "1.0.1",
        None,
        Some(&rig.compute),
        &pipelines,
        &key,
    );
    rig.alice.packages().upload(mpk, None).await.unwrap();
    rig.alice
        .apps()
        .upgrade(
            &rig.app,
            typed(json!({ "version": "1.0.1" })),
            Some(&mut rig.pk),
        )
        .await
        .unwrap();
    let fresh = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let now = rig.ended(&fresh).await;
    assert_eq!(
        now["version"], "1.0.1",
        "a new start uses the upgraded release: {now}"
    );
    assert!(now["steps"].get("d").is_some(), "{now}");

    let retried = rig
        .alice
        .retry_pipeline_run(&rig.app, &first, json!({}))
        .await
        .unwrap();
    let second = retried["run"].as_str().unwrap();
    let done = rig.ended(second).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["version"], "1.0.0", "{done}");
    assert_eq!(done["hash"], original["hash"], "{done}");
    assert!(
        done["steps"].get("d").is_none(),
        "the old definition: {done}"
    );
    assert_eq!(
        done["steps"]["a"]["cached"], false,
        "an intermediate is computed again, never taken from another run: {done}"
    );
}
