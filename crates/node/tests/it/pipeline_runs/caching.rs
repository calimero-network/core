//! The step cache and idempotency: reruns run only the steps a changed param reaches,
//! repeated starts are the same run, `cache: false`, cached fan-out items, and secret params.

use super::*;

const SALTED: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: salted
params:
  salt: { type: string, secret: true }
  tag: { type: string, default: plain }
steps:
  a: { method: echo, args: { value: [params.salt, params.tag] } }
outputs: [a.outputs]
";

/// A rerun with one parameter changed runs only the steps that parameter reaches; the others are
/// answered from the step cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn rerunning_with_one_changed_param_runs_only_the_steps_it_reaches() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    let docs = json!({ "docs": [file] });
    let first = rig
        .start_run("partial", docs.clone(), json!({ "p": "one" }))
        .await;
    let first = rig.ended(&first).await;
    assert_eq!(first["state"], "succeeded", "{first}");
    assert!(!cached(&first, "a") && !cached(&first, "b"), "{first}");
    assert_eq!(rig.all_records().len(), 3);

    let second = rig
        .start_run("partial", docs.clone(), json!({ "p": "two" }))
        .await;
    let second = rig.ended(&second).await;
    assert_eq!(second["state"], "succeeded", "{second}");
    assert!(cached(&second, "a"), "a does not read p: {second}");
    assert!(!cached(&second, "b") && !cached(&second, "c"), "{second}");
    assert_eq!(rig.all_records().len(), 5, "only b and c ran");
    let a_run = step_runs(&second, "a");
    assert!(
        rig.leader()
            .hosted(&rig.app)
            .unwrap()
            .read_local(|m, _| m.run_record(&a_run[0]))
            .is_none(),
        "a cached step has no run record, so no usage"
    );
    assert_eq!(output_ids(&second, "a"), output_ids(&first, "a"));

    let third = rig.start_run("partial", docs, json!({ "p": "one" })).await;
    let third = rig.ended(&third).await;
    assert_eq!(third["state"], "succeeded", "{third}");
    for step in ["a", "b", "c"] {
        assert!(cached(&third, step), "{step}: {third}");
    }
    assert_eq!(rig.all_records().len(), 5, "no run record at all");
    assert_eq!(third["steps"]["c"]["result"], first["steps"]["c"]["result"]);
}

/// A start or retry sent again with its idempotency key, as a CI job does after a timeout, answers
/// the run the first one started; the same key with another body is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_repeated_with_its_idempotency_key_is_the_same_run() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    let start = |body: Value| rig.alice.start_pipeline_run_with(&rig.app, "partial", body);
    let reused = |e: calimero_client::Error| matches!(&e, calimero_client::Error::Api { status: 409, code, .. } if code == "IDEMPOTENCY_KEY_REUSED");
    let body =
        json!({ "inputs": { "docs": [file] }, "params": { "p": "one" }, "idempotencyKey": "ci-1" });
    let first = start(body.clone()).await.unwrap();
    assert_eq!(
        start(body.clone()).await.unwrap(),
        first,
        "the same run, the same answer"
    );
    let run = first["run"].as_str().unwrap().to_owned();
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(
        start(body.clone()).await.unwrap(),
        first,
        "an ended run is still the same run"
    );

    let mut other = body.clone();
    other["params"]["p"] = json!("two");
    assert!(reused(start(other).await.unwrap_err()));

    let mut keyless = body.clone();
    let _key = keyless.as_object_mut().unwrap().remove("idempotencyKey");
    let fresh = start(keyless).await.unwrap();
    assert_ne!(fresh["run"], first["run"], "no key, a new run");
    let _ended = rig.ended(fresh["run"].as_str().unwrap()).await;

    let retry = json!({ "idempotencyKey": "ci-2" });
    let once = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, retry.clone())
        .await
        .unwrap();
    let twice = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, retry)
        .await
        .unwrap();
    assert_eq!(once, twice, "a repeated retry is the same run");
    assert_eq!(once["retryOf"], json!(run));
    let as_start = json!({ "inputs": { "docs": [file] }, "idempotencyKey": "ci-2" });
    assert!(
        reused(start(as_start).await.unwrap_err()),
        "a retry's key is not a start's"
    );
    let both = json!({ "inputs": { "docs": [file] }, "idempotencyKey": "ci-3" });
    let (x, y) = tokio::join!(start(both.clone()), start(both));
    assert_eq!(
        x.unwrap(),
        y.unwrap(),
        "two starts racing with one key are one run"
    );
    for bad in [String::new(), "k".repeat(257)] {
        let body = json!({ "inputs": { "docs": [file] }, "idempotencyKey": bad });
        let err = start(body).await.unwrap_err();
        assert!(
            matches!(&err, calimero_client::Error::Api { status: 400, code, .. } if code == "BAD_IDEMPOTENCY_KEY"),
            "{err:?}"
        );
    }
}

/// A key whose run the app has dropped starts a new run: the old run's step runs, which the app
/// keeps longer than the run itself, never collide with the new run's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_whose_run_was_dropped_starts_a_new_run() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    let keyed = json!({ "inputs": { "docs": [file] }, "idempotencyKey": "ci-1" });
    let start =
        |name: &'static str, body: Value| rig.alice.start_pipeline_run_with(&rig.app, name, body);
    let first = start("fresh", keyed.clone()).await.unwrap();
    let first = first["run"].as_str().unwrap().to_owned();
    assert_eq!(rig.ended(&first).await["state"], "succeeded");
    for _ in 0..FINISHED_PIPELINE_RUNS_KEPT / MAX_ACTIVE_PIPELINE_RUNS {
        let batch = (0..MAX_ACTIVE_PIPELINE_RUNS)
            .map(|_| start("partial", json!({ "inputs": { "docs": [file] } })));
        for filler in futures_util::future::join_all(batch).await {
            let _ended = rig.ended(filler.unwrap()["run"].as_str().unwrap()).await;
        }
    }
    let dropped = rig.alice.pipeline_run(&rig.app, &first).await;
    assert!(dropped.is_err(), "the first run is dropped: {dropped:?}");

    let again = start("fresh", keyed).await.unwrap();
    let again = again["run"].as_str().unwrap().to_owned();
    assert_ne!(again, first, "a new run under a new id");
    let done = rig.ended(&again).await;
    assert_eq!(done["state"], "succeeded", "{done}");
}

/// A `secret` param reaches the job, a retry and the step cache, while the run view and the
/// receipt show only its keyed hash.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_secret_param_reaches_the_job_but_not_the_view_or_the_receipt() {
    let mut rig = Rig::start(&[JOB_A]).await;
    // The rig's bundle is at its pipeline cap: a v2 release carries this one.
    let v2 = calimero_app_build::with_abi(&rig.compute, &{
        let mut abi = calimero_app_build::abi_of(&rig.compute).unwrap().unwrap();
        abi["build"] = json!(2);
        abi
    })
    .unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let mpk = mpk_with_pipelines(
        "com.test.job",
        "2.0.0",
        None,
        Some(&v2),
        &[("pipelines/salted.yaml", SALTED)],
        &key,
    );
    let _installed = rig.alice.packages().upload(mpk, None).await.unwrap();
    let up = rig
        .alice
        .apps()
        .upgrade(
            &rig.app,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut rig.pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let salt = "pepper-7f3a9c";
    let first = rig
        .start_run("salted", json!({}), json!({ "salt": salt }))
        .await;
    let done = rig.ended(&first).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(
        done["steps"]["a"]["result"],
        json!([salt, "plain"]),
        "the job got it"
    );
    assert_eq!(done["secretParams"], json!(["salt"]), "{done}");
    assert_eq!(done["params"]["tag"], "plain");
    let shown = done["params"]["salt"]["hmacSha256"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(shown.len(), 64, "{done}");
    assert!(!done["params"].to_string().contains(salt), "{done}");

    let answer = rig.alice.pipeline_receipt(&rig.app, &first).await.unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, &first, &answer)
        .await
        .unwrap();
    assert_eq!(receipt.params["salt"], json!({ "hmacSha256": shown }));
    assert!(!serde_json::to_string(&answer).unwrap().contains(salt));

    let retried = rig
        .alice
        .retry_pipeline_run(&rig.app, &first, json!({}))
        .await
        .unwrap();
    let again = rig.ended(retried["run"].as_str().unwrap()).await;
    assert_eq!(again["state"], "succeeded", "{again}");
    assert!(cached(&again, "a"), "the same salt hits the cache: {again}");
    assert_eq!(again["steps"]["a"]["result"], json!([salt, "plain"]));
    assert_ne!(
        again["params"]["salt"]["hmacSha256"],
        json!(shown),
        "a hash per run"
    );

    let keyed = json!({ "params": { "salt": salt }, "idempotencyKey": "ci-s" });
    let start = || {
        rig.alice
            .start_pipeline_run_with(&rig.app, "salted", keyed.clone())
    };
    let once = start().await.unwrap();
    assert_eq!(
        start().await.unwrap(),
        once,
        "a repeated key is the same run"
    );
}

/// A step with `cache: false` runs every time, never answered from the step cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_step_with_cache_false_always_runs() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    for n in 1..=2 {
        let run = rig
            .start_run("fresh", json!({ "docs": [file] }), json!({}))
            .await;
        let done = rig.ended(&run).await;
        assert_eq!(done["state"], "succeeded", "{done}");
        assert!(!cached(&done, "a"), "{done}");
        assert_eq!(rig.all_records().len(), n, "run {n} ran the step");
    }
}

/// A `forEach` step run again over the same items answers each one from the step cache instead of
/// starting a run for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_reuses_its_cached_items() {
    let rig = Rig::start(&[JOB_A]).await;
    let files = rig
        .uploads(&["item one".to_owned(), "item two".to_owned()])
        .await;
    let first = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let first = rig.ended(&first).await;
    assert_eq!(first["state"], "succeeded", "{first}");
    assert_eq!(first["steps"]["each"]["cachedItems"], 0);
    assert_eq!(rig.all_records().len(), 2);
    let again = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let again = rig.ended(&again).await;
    assert_eq!(again["state"], "succeeded", "{again}");
    assert!(cached(&again, "each"), "{again}");
    assert_eq!(again["steps"]["each"]["cachedItems"], 2);
    assert_eq!(rig.rest_of(&again, "each"), rig.rest_of(&first, "each"));
    assert_eq!(rig.all_records().len(), 2, "no new run");
}

/// A step that writes its input back out makes the file its caller uploaded (a file is named by
/// its bytes), held as the run's intermediate output: the uploader still starts a run over it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_restarts_over_an_upload_a_step_wrote_back_out() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"written back out by check").await;
    let docs = json!({ "docs": [file] });
    let first = rig.start_run("resume", docs.clone(), json!({})).await;
    let first = rig.ended(&first).await;
    assert_eq!(first["state"], "succeeded", "{first}");
    let raw: [u8; 32] = hex::decode(&file).unwrap().try_into().unwrap();
    let seal = rig
        .leader()
        .hosted(&rig.app)
        .unwrap()
        .read_local(|m, _| m.file_record(&raw));
    let (_, seal) = seal.expect("the upload is still a file");
    assert!(
        seal.output && seal.held,
        "each's output is the upload itself, held: {seal:?}"
    );
    let again = rig
        .alice
        .start_pipeline_run(&rig.app, "resume", docs, json!({}))
        .await
        .unwrap_or_else(|e| panic!("the uploader starts a run over its own file: {e}"));
    let again = rig.ended(again["run"].as_str().unwrap()).await;
    assert_eq!(again["state"], "succeeded", "{again}");
}
