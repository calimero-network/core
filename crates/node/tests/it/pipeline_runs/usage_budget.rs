//! Usage budgets: `maxUsage` against a run's fuel and wall time, and a run that stops admitting
//! work before it crosses its budget.

use super::retries::runs_of;
use super::*;

/// On a pool too small for a wide wave, a finished job gives back what it was granted and used
/// nothing of, so the same budget that holds a wide wave to three jobs lets the step finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_held_to_its_pool_can_finish_under_a_budget_a_wide_wave_passes() {
    let rig = Rig::start_budgeted(&[JOB_A]).await;
    let files = files_for(&rig, 6).await;
    let budget = 3 * CHECK_FUEL;
    let started = start_budgeted(
        &rig.alice,
        &rig,
        "costed",
        budgeted(&files, &max_usage(budget, AMPLE_WALL_MS)),
    )
    .await
    .unwrap();
    let done = rig.ended(started["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let so_far: u64 = done["usageSoFar"]["fuel"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(so_far > 0 && so_far <= budget, "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_by_an_api_key_needs_a_max_usage() {
    let mut rig = Rig::start(&[]).await;
    let unscoped = rig.key_client(json!({})).await.unwrap();
    let scoped = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let scoped = rig.key_client(scoped).await.unwrap();
    let required = (400, "MAX_USAGE_REQUIRED".to_owned());
    for key in [&unscoped, &scoped] {
        let e = start_budgeted(key, &rig, "slow", json!({})).await;
        assert_eq!(refused(e), required);
    }
    assert!(rig.runs().await.is_empty(), "the refusals logged nothing");

    // A person's start is not held to a budget, and a key's start with one is taken.
    let person = rig.start_run("slow", json!({}), json!({})).await;
    let body = json!({ "maxUsage": ample_usage() });
    let _run = start_budgeted(&unscoped, &rig, "empty", body)
        .await
        .unwrap();
    let _c = rig
        .alice
        .cancel_pipeline_run(&rig.app, &person)
        .await
        .unwrap();
    rig.ended(&person).await;
    let retry = format!("apps/{}/pipeline-runs/{person}/retry", rig.app);
    let again = |body: Value| {
        let req = Request::new(Method::POST, retry.clone()).json(body);
        unscoped.transport().json(req)
    };
    assert_eq!(
        refused(again(json!({})).await),
        required,
        "a retry is a start"
    );
    let body = json!({ "maxUsage": ample_usage() });
    let retried = again(body).await.unwrap();
    assert_eq!(retried["retryOf"], json!(person), "{retried}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_by_an_app_needs_a_max_usage() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let args = json!({ "app": rig.app, "pipeline": "slow", "inputs": {} });
    let e = rig
        .alice
        .apps()
        .call(&site, "pipelineStart", Some(args), None, None)
        .await
        .unwrap_err();
    assert_eq!(refusal(e).0, "MAX_USAGE_REQUIRED");
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_malformed_max_usage_is_refused() {
    let rig = Rig::start_budgeted(&[]).await;
    let file = rig.upload(b"one").await;
    for usage in [
        json!({ "fuel": "many", "wallMs": "1" }),
        json!({ "fuel": "0", "wallMs": "1000" }),
        json!({ "fuel": "1", "wallMs": "0" }),
        json!({ "fuel": "-1", "wallMs": "1" }),
    ] {
        let body = budgeted(std::slice::from_ref(&file), &usage);
        let e = start_budgeted(&rig.alice, &rig, "costed", body).await;
        assert_eq!(refused(e), (400, "BAD_MAX_USAGE".to_owned()), "{usage}");
    }
    for usage in [
        json!({ "fuel": "1" }),
        json!({ "wallMs": "1" }),
        json!({ "fuel": 1, "wallMs": 1 }),
    ] {
        let body = budgeted(std::slice::from_ref(&file), &usage);
        let e = start_budgeted(&rig.alice, &rig, "costed", body).await;
        // A body the route's type does not read is `422`, as for any other route.
        assert_eq!(refused(e), (422, "ERROR".to_owned()), "{usage}");
    }
    assert!(rig.runs().await.is_empty(), "the refusals logged nothing");
}

/// Jobs that burn all the fuel they are given: a fan-out whose caps add up past the budget stops
/// once the budget is spent, never granting a job more than was left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_stops_at_its_fuel_budget() {
    let rig = Rig::start_budgeted(&[JOB_A, JOB_A + 1, JOB_A + 2]).await;
    let files = files_for(&rig, 6).await;
    let budget = 3 * BURN_FUEL + BURN_FUEL / 2;
    let usage = max_usage(budget, AMPLE_WALL_MS);
    let started = start_budgeted(&rig.alice, &rig, "burnt", budgeted(&files, &usage))
        .await
        .unwrap();
    assert!(started["worstCase"]["fuel"].is_string(), "{started}");
    assert!(started["worstCase"]["wallMs"].is_string(), "{started}");
    let run = started["run"].as_str().unwrap();
    let done = rig.ended(run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(
        done["steps"]["each"]["reason"], "BUDGET_EXHAUSTED",
        "{done}"
    );
    assert_eq!(done["usage"]["maxUsage"]["fuel"], json!(budget.to_string()));

    let jobs = runs_of(&rig, run);
    assert!(
        jobs.len() >= 4 && jobs.len() < 6,
        "{} jobs: {done}",
        jobs.len()
    );
    let granted: Vec<u64> = jobs.iter().map(|(_, r)| r.caps.fuel).collect();
    assert!(granted.iter().all(|f| *f <= BURN_FUEL), "{granted:?}");
    assert!(
        granted.iter().any(|f| *f < BURN_FUEL),
        "a job got what was left: {granted:?}"
    );
    let used: u64 = jobs
        .iter()
        .map(|(_, r)| r.final_.as_ref().map_or(0, |f| f.usage.fuel))
        .sum();
    assert!(used <= budget, "{used} of {budget}: {done}");
    let so_far: u64 = done["usageSoFar"]["fuel"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(so_far <= budget, "{done}");
}

/// Jobs that run to their wall cap: the sum of what the jobs were granted is the budget, and the
/// run ends with the budget's reason once none more can start.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_stops_at_its_wall_budget() {
    let rig = Rig::start_budgeted(&[JOB_A, JOB_A + 1, JOB_A + 2]).await;
    let files = files_for(&rig, 6).await;
    let budget_ms = (2 * SPIN_WALL_SECS + 1) * 1000;
    let usage = max_usage(AMPLE_FUEL, budget_ms);
    let started = start_budgeted(&rig.alice, &rig, "spun", budgeted(&files, &usage))
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap();
    let done = rig.ended(run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(
        done["steps"]["each"]["reason"], "BUDGET_EXHAUSTED",
        "{done}"
    );
    let mut granted: Vec<u64> = runs_of(&rig, run)
        .iter()
        .map(|(_, r)| u64::from(r.caps.wall_secs))
        .collect();
    granted.sort_unstable();
    assert_eq!(granted, [1, 2, 2], "{done}");
    let so_far: u64 = done["usageSoFar"]["wallMs"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(so_far <= budget_ms, "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_budget_that_admits_no_job_ends_the_run_with_its_reason() {
    let rig = Rig::start_budgeted(&[JOB_A]).await;
    let files = files_for(&rig, 3).await;
    // Under a second of wall time is not enough for any job.
    let usage = max_usage(AMPLE_FUEL, 999);
    let started = start_budgeted(&rig.alice, &rig, "costed", budgeted(&files, &usage))
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap();
    let done = rig.ended(run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(
        done["steps"]["each"]["reason"], "BUDGET_EXHAUSTED",
        "{done}"
    );
    assert!(runs_of(&rig, run).is_empty(), "no job started: {done}");
    assert_eq!(done["usageSoFar"]["fuel"], "0", "{done}");
    assert_eq!(done["usageSoFar"]["wallMs"], "0", "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_budget_above_the_work_lets_the_run_succeed() {
    let rig = Rig::start_budgeted(&[JOB_A, JOB_A + 1, JOB_A + 2]).await;
    let files = files_for(&rig, 4).await;
    let usage = ample_usage();
    let started = start_budgeted(&rig.alice, &rig, "costed", budgeted(&files, &usage))
        .await
        .unwrap();
    let done = rig.ended(started["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let fuel: u64 = done["usageSoFar"]["fuel"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(fuel > 0 && fuel < AMPLE_FUEL, "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_carries_the_max_usage_it_was_given() {
    let rig = Rig::start_budgeted(&[JOB_A]).await;
    let files = files_for(&rig, 2).await;
    let first = rig
        .alice
        .start_pipeline_run_with(&rig.app, "costed", json!({ "inputs": { "docs": files } }))
        .await
        .unwrap();
    let first = first["run"].as_str().unwrap();
    rig.ended(first).await;
    let usage = ample_usage();
    let retry = format!("apps/{}/pipeline-runs/{first}/retry", rig.app);
    let req = Request::new(Method::POST, retry).json(json!({ "maxUsage": usage }));
    let retried = rig.alice.transport().json(req).await.unwrap();
    assert!(retried["worstCase"]["fuel"].is_string(), "{retried}");
    let run = rig.ended(retried["run"].as_str().unwrap()).await;
    assert_eq!(run["usage"]["maxUsage"], usage, "{run}");
}
