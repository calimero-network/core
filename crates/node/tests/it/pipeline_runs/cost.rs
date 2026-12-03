//! Cost caps: `maxCost` against the price table, and a run that stops admitting work
//! before it crosses its cap.

use super::*;

async fn start_capped(rig: &Rig, files: &[String], max_cost: u64) -> Value {
    let body = json!({ "inputs": { "docs": files }, "maxCost": max_cost.to_string() });
    rig.alice
        .start_pipeline_run_with(&rig.app, "costed", body)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn max_cost_without_a_price_table_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"one").await;
    let body = json!({ "inputs": { "docs": [file] }, "maxCost": "1000" });
    let err = rig
        .alice
        .start_pipeline_run_with(&rig.app, "costed", body)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("NO_PRICE_TABLE"), "{err}");
    assert!(matches!(
        err,
        calimero_client::Error::Api { status: 409, .. }
    ));
    assert!(rig.alice.pipeline_runs(&rig.app).await.unwrap()["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    let body = json!({ "inputs": { "docs": [file] }, "maxCost": "many" });
    set_prices(&rig).await;
    let err = rig
        .alice
        .start_pipeline_run_with(&rig.app, "costed", body)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("BAD_MAX_COST"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_stops_admitting_before_it_crosses_its_cost_cap() {
    // Places for a wave of four, so the cap and not the queue is what holds the step back.
    let rig = Rig::start(&[JOB_A, JOB_A + 1, JOB_A + 2]).await;
    set_prices(&rig).await;
    let mut files = Vec::new();
    for i in 0..6 {
        files.push(rig.upload(format!("document {i}").as_bytes()).await);
    }
    // Below one run's worst case the step starts nothing and fails with the cap.
    let probe = start_capped(&rig, &files, 1).await;
    assert_eq!(probe["worstCase"], json!((20 * CHECK_RUN_COST).to_string()));
    let none = rig.ended(probe["run"].as_str().unwrap()).await;
    assert_eq!(none["state"], "failed", "{none}");
    assert_eq!(none["steps"]["each"]["reason"], "COST_CAP", "{none}");
    assert_eq!(none["steps"]["each"]["runs"], json!([]), "{none}");
    assert_eq!(none["costSoFar"], "0", "{none}");

    // Three worst cases fit, six items need more: exactly three runs are created.
    let max_cost = 3 * CHECK_RUN_COST;
    let started = start_capped(&rig, &files, max_cost).await;
    let run = started["run"].as_str().unwrap();
    let done = rig.ended(run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["steps"]["each"]["status"], "failed", "{done}");
    assert_eq!(done["steps"]["each"]["reason"], "COST_CAP", "{done}");
    assert_eq!(done["steps"]["each"]["runs"].as_array().unwrap().len(), 3);
    let linked = |r: &RunRecord| r.pipeline.as_ref().is_some_and(|l| l.run == run);
    assert_eq!(rig.all_records().iter().filter(|r| linked(r)).count(), 3);
    let so_far: u64 = done["costSoFar"].as_str().unwrap().parse().unwrap();
    assert!(so_far > 0 && so_far <= max_cost, "{done}");
    assert_eq!(done["cost"]["maxCost"], json!(max_cost.to_string()));
    assert_eq!(done["cost"]["priceVersion"], 1);
    assert_eq!(done["steps"]["each"]["cost"], done["costSoFar"], "{done}");
}

/// On a pool too small for a wide wave, finished runs count at what they used, so the same cap that
/// stops a wide wave at three runs lets the step finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_held_to_its_pool_can_finish_under_a_cap_a_wide_wave_crosses() {
    let rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let mut files = Vec::new();
    for i in 0..6 {
        files.push(rig.upload(format!("document {i}").as_bytes()).await);
    }
    let max_cost = 3 * CHECK_RUN_COST;
    let started = start_capped(&rig, &files, max_cost).await;
    let done = rig.ended(started["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let so_far: u64 = done["costSoFar"].as_str().unwrap().parse().unwrap();
    assert!(so_far <= max_cost, "{done}");
}
