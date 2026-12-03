//! Pipeline keys: an API key scoped to pipelines reaches the pipelines, files, segments
//! and methods it names and nothing else, and ends with its account's access.

use super::*;

#[allow(clippy::result_large_err, reason = "the client's own error type")]
impl Rig {
    /// A client holding a new API key of alice's, made as `body` asks, with her passkey.
    async fn key_client(&mut self, body: Value) -> Result<Client, calimero_client::Error> {
        let req = Request::new(Method::POST, "auth/apikeys").json(body);
        let made = self.alice.transport().confirmed(req, &mut self.pk).await?;
        let client = self.c.client(1);
        client.use_api_key(made["key"].as_str().unwrap()).await;
        Ok(client)
    }

    /// `client`'s capped start of `pipeline` on `app`: the run's id.
    async fn capped_start(
        &self,
        client: &Client,
        app: &str,
        pipeline: &str,
    ) -> Result<String, calimero_client::Error> {
        let body = json!({ "maxCost": AMPLE_COST.to_string() });
        let started = client.start_pipeline_run_with(app, pipeline, body).await?;
        Ok(started["run"].as_str().unwrap().to_owned())
    }
}

fn not_this_key() -> (u16, String) {
    (403, "FORBIDDEN".to_owned())
}

fn no_such_run() -> (u16, String) {
    (404, "NOT_FOUND".to_owned())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_starts_reads_and_cancels_the_pipeline_it_names() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();

    let e = key.estimate_pipeline(&rig.app, "slow", json!({})).await;
    let _estimate = e.unwrap();
    let run = rig.capped_start(&key, &rig.app, "slow").await.unwrap();
    let seen = key.pipeline_run(&rig.app, &run).await.unwrap();
    assert_eq!(seen["caller"]["kind"], "apiKey", "{seen}");
    let newer = rig.start_run("empty", json!({}), json!({})).await;
    let listed = key.apps().pipelines_list(&rig.app, Some("1")).await;
    let listed: Value = wire(listed.unwrap());
    assert_eq!(
        listed["runs"][0]["id"],
        json!(run),
        "past {newer}: {listed}"
    );
    let mut events = Box::pin(key.pipeline_run_events(&rig.app, &run).await.unwrap());
    assert!(events.next().await.is_some(), "the run's snapshot");
    let e = key.pipeline_receipt(&rig.app, &run).await;
    assert_eq!(refused(e).1, "RUN_NOT_ENDED");
    let _c = key.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    rig.ended(&run).await;
    let again = json!({ "maxCost": AMPLE_COST.to_string() });
    let _retried = key.retry_pipeline_run(&rig.app, &run, again).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_reaches_no_other_pipeline() {
    // With no job node the run keeps going, so every route has a run it could act on.
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let going = rig.start_run("empty", json!({}), json!({})).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();
    let app = &rig.app;

    let e = rig.capped_start(&key, app, "empty").await;
    assert_eq!(refused(e), not_this_key(), "start");
    let e = key.estimate_pipeline(app, "empty", json!({})).await;
    assert_eq!(refused(e), not_this_key(), "estimate");
    let e = key.pipeline_run(app, &going).await;
    assert_eq!(refused(e), no_such_run(), "read");
    let e = key.pipeline_receipt(app, &going).await;
    assert_eq!(refused(e), no_such_run(), "receipt");
    let e = key.pipeline_run_events(app, &going).await.map(|_| ());
    assert_eq!(refused(e), no_such_run(), "events");
    let again = json!({ "maxCost": AMPLE_COST.to_string() });
    let e = key.retry_pipeline_run(app, &going, again).await;
    assert_eq!(refused(e), no_such_run(), "retry");
    let e = key.cancel_pipeline_run(app, &going).await;
    assert_eq!(refused(e), no_such_run(), "cancel");
    let listed = key.pipeline_runs(app).await.unwrap();
    assert_eq!(
        listed["runs"],
        json!([]),
        "only runs of the key's pipelines"
    );
    assert_eq!(rig.run(&going).await["cancelRequested"], false);
    assert_eq!(rig.runs().await.len(), 1, "nothing was started");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_reaches_no_other_app_and_nothing_else() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    let body = json!({ "name": "second", "package": "com.test.job", "version": "1.0.0" });
    let second = rig.alice.apps().create(typed(body)).await.unwrap().app_id;
    let body = json!({ "apps": [rig.app, site], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();
    let unnamed = rig.capped_start(&key, &second, "slow").await;
    assert_eq!(refused(unnamed), not_this_key(), "another app");

    let args = json!({ "key": "k", "value": "v" });
    let e = key.apps().call(&site, "set", Some(args), None, None).await;
    assert_eq!(refused(e), not_this_key(), "an app method");
    let args = json!({ "key": "k" });
    let e = key.apps().view(&site, "get", Some(args), None, None).await;
    assert_eq!(refused(e), not_this_key(), "an app view");
    let e = key.upload_bytes(&rig.app, b"doc".to_vec()).await;
    assert_eq!(refused(e).0, 403, "a file upload");
    let only = (403, "PIPELINE_KEY_ONLY".to_owned());
    assert_eq!(refused(key.auth().me().await), only, "the account");
    assert_eq!(
        refused(key.apps().get(&rig.app).await),
        only,
        "an app's record"
    );
    let e = key.auth().alias_set("mine", &rig.app).await;
    assert_eq!(refused(e), only, "an alias");
    let e = key.package_pipelines("com.test.job", "1.0.0").await;
    assert_eq!(refused(e), only, "a release");
}

/// A pipeline key calls no app method; naming `__blob` lets it upload the files it starts runs over.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_calls_only_the_methods_it_also_names() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let up = key.upload_bytes(&rig.app, b"doc".to_vec()).await.unwrap();
    let body = json!({
        "inputs": { "docs": [up["id"]] }, "maxCost": AMPLE_COST.to_string()
    });
    let _run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let e = rig.capped_start(&key, &rig.app, "slow").await;
    assert_eq!(refused(e), not_this_key(), "another pipeline");
}

/// `__blob` on a pipeline key uploads, and reads only the files its pipelines' runs took in or
/// made: not another run's files, nor a file someone else uploaded, and it deletes none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_with_blob_reaches_only_its_pipelines_files() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let id = |up: &Value| up["id"].as_str().unwrap().to_owned();

    let theirs = id(&rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap());
    let other = rig
        .start_run("small", json!({ "docs": [theirs] }), json!({}))
        .await;
    let other = output_ids(&rig.ended(&other).await, "each");
    assert!(!other.is_empty(), "the other pipeline made files");

    let mine = id(&key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap());
    let body = json!({ "inputs": { "docs": [mine] }, "maxCost": AMPLE_COST.to_string() });
    let run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let made = output_ids(&rig.ended(run["run"].as_str().unwrap()).await, "b");

    let listed: Value = wire(key.apps().files_list(&rig.app).await.unwrap());
    let listed: Vec<&str> = listed["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    for file in &made {
        assert!(listed.contains(&file.as_str()), "its own file {file}");
        key.apps().file_info(&rig.app, file).await.unwrap();
    }
    let bytes = key.export_file(&rig.app, &made[0]).await.unwrap();
    assert!(!bytes.is_empty(), "its run's output reads");
    let e = key.apps().file_info(&rig.app, &mine).await;
    assert_eq!(refused(e).0, 404, "its own upload a run took in is held");
    for file in other.iter().chain([&theirs]) {
        assert!(!listed.contains(&file.as_str()), "listed {file}");
        let e = key.apps().file_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "info of {file}");
        let e = key.export_file(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "export of {file}");
        let e = key.apps().blob_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "blob info of {file}");
        let e = key.apps().blob_download(&rig.app, file, None).await;
        assert_eq!(refused(e).0, 404, "download of {file}");
    }
    let blobs: Value = wire(key.apps().blob_list(&rig.app).await.unwrap());
    let blobs = blobs["blobs"].as_array().unwrap();
    assert!(blobs
        .iter()
        .all(|b| !other.contains(&b["id"].as_str().unwrap().to_owned())));

    for file in made.iter().chain(&other).chain([&mine, &theirs]) {
        let e = key.apps().blob_delete(&rig.app, file).await;
        assert_eq!(refused(e).0, 403, "a pipeline key deletes {file}");
        let e = key.apps().blob_revoke(&rig.app, file).await;
        assert_eq!(refused(e).0, 403, "a pipeline key revokes {file}");
    }
    key.apps().file_info(&rig.app, &made[0]).await.unwrap();
}

/// The status a `GET` of `path` answers.
async fn status_of(client: &Client, path: String) -> u16 {
    let req = Request::new(Method::GET, path);
    client
        .transport()
        .send(req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// A pipeline key starts, retries and starts again over its own upload, though a run holds it; the
/// person's upload a run holds is refused to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_names_its_own_upload_again_and_not_the_persons() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let start = |docs: &str| {
        let body = json!({ "inputs": { "docs": [docs] }, "maxCost": AMPLE_COST.to_string() });
        key.start_pipeline_run_with(&rig.app, "chain", body)
    };
    let first = start(&mine).await.unwrap();
    let first = first["run"].as_str().unwrap().to_owned();
    let _done = rig.ended(&first).await;
    let again = start(&mine).await;
    assert!(
        again.is_ok(),
        "a second start over its own upload: {again:?}"
    );
    let cost = json!({ "maxCost": AMPLE_COST.to_string() });
    let retry = key.retry_pipeline_run(&rig.app, &first, cost).await;
    assert!(retry.is_ok(), "a retry of the first run: {retry:?}");

    let theirs = rig.upload(b"the person's").await;
    let _held = rig
        .start_run("chain", json!({ "docs": [theirs.clone()] }), json!({}))
        .await;
    let e = start(&theirs).await;
    assert_eq!(
        refused(e),
        (410, "INPUT_EXPIRED".to_owned()),
        "the person's"
    );
}

/// A pipeline key starts a run only over files its pipelines already took in or made, or that
/// it uploaded itself: a file id it merely knows is not a way to read someone else's file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_takes_in_only_files_it_may_reach() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let theirs = rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap();
    let theirs = theirs["id"].as_str().unwrap().to_owned();
    let start = |docs: &str| {
        let body = json!({ "inputs": { "docs": [docs] }, "maxCost": AMPLE_COST.to_string() });
        key.start_pipeline_run_with(&rig.app, "chain", body)
    };
    let e = start(&theirs).await;
    assert_eq!(
        refused(e),
        (410, "INPUT_EXPIRED".to_owned()),
        "someone else's file"
    );
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
    let e = key.export_file(&rig.app, &theirs).await;
    assert_eq!(refused(e).0, 404, "and it is no more readable");

    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let run = start(&mine).await.unwrap();
    let done = rig.ended(run["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let made = output_ids(&done, "b");
    let again = start(&made[0]).await;
    again.unwrap();
    assert_eq!(
        rig.runs().await.len(),
        2,
        "its own upload and its run's final output"
    );
}

/// A pipeline key's uploads are bounded; a person's are not held to its cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_keys_uploads_are_bounded() {
    let mut rig = Rig::start(&[]).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let over = 2u64 << 30;
    let e = key.apps().upload_begin(&rig.app, over, None).await;
    assert_eq!(
        refused(e),
        (429, "KEY_UPLOAD_LIMIT".to_owned()),
        "past the key's bytes"
    );
    let begun = rig.alice.apps().upload_begin(&rig.app, over, None).await;
    assert_ne!(
        begun
            .map(|_| ())
            .map_err(|e| e.code().map(str::to_owned))
            .err(),
        Some(Some("KEY_UPLOAD_LIMIT".to_owned())),
        "a person is not held to it"
    );
}

/// The deprecated run log route and the file segments are files' routes: a pipeline key reaches
/// neither another file's segments nor a run's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_reaches_no_segment_or_log_it_may_not() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let theirs = rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap();
    let theirs = theirs["id"].as_str().unwrap().to_owned();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let body = json!({ "inputs": { "docs": [mine] }, "maxCost": AMPLE_COST.to_string() });
    let run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let done = rig.ended(run["run"].as_str().unwrap()).await;

    let made = output_ids(&done, "b").remove(0);
    let segment = |id: &str| format!("apps/{}/files/{id}/segments/0", rig.app);
    assert_eq!(
        status_of(&key, segment(&theirs)).await,
        404,
        "another file's segment"
    );
    assert_eq!(
        status_of(&key, segment(&made)).await,
        200,
        "its run's output's segment"
    );
    let logs = format!("apps/{}/runs/{}/logs", rig.app, step_run(&done, "a"));
    assert_eq!(status_of(&key, logs.clone()).await, 403, "a run's log");
    assert_eq!(
        status_of(&rig.alice, logs).await,
        200,
        "a person's is unchanged"
    );
}

/// Begins from one key, all at once, never hold more than its cap: the check and the session
/// are one step.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_begins_of_one_key_stay_within_its_cap() {
    let mut rig = Rig::start(&[]).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let size = 400u64 << 20;
    let begins = (0..4).map(|_| key.apps().upload_begin(&rig.app, size, None));
    let results = futures_util::future::join_all(begins).await;
    let admitted = results.iter().filter(|r| r.is_ok()).count();
    assert!(
        admitted <= 2,
        "{admitted} begins of 400 MiB passed a 1 GiB cap"
    );
    assert!(admitted >= 1, "the cap still admits what fits");
}

/// A file read by a key checks its reach with the leader once per export, not per segment.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_segment_of_an_authorised_export_does_not_rescan() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let body = json!({ "inputs": { "docs": [mine] }, "maxCost": AMPLE_COST.to_string() });
    let run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let done = rig.ended(run["run"].as_str().unwrap()).await;
    let made = output_ids(&done, "b").remove(0);

    let before = calimero_node::testing::key_scans();
    let _bytes = key.export_file(&rig.app, &made).await.unwrap();
    for _ in 0..5 {
        let path = format!("apps/{}/files/{made}/segments/0", rig.app);
        assert_eq!(status_of(&key, path).await, 200);
    }
    let scans = calimero_node::testing::key_scans() - before;
    assert_eq!(
        scans, 1,
        "one scan for the export and none for its segments"
    );
}

/// A key reaches nothing until a run of its pipelines takes a file in or makes it: whether it has
/// no runs yet or a leader that does not list files (an older one) answers, a file is a 404, never
/// a 503 to retry and never every file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_with_no_files_listed_reaches_none() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let theirs = rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap();
    let theirs = theirs["id"].as_str().unwrap().to_owned();
    for (why, file) in [
        ("its own upload, before any run", &mine),
        ("another's", &theirs),
    ] {
        let e = key.apps().file_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "no runs yet: {why}");
    }
    let listed: Value = wire(key.apps().files_list(&rig.app).await.unwrap());
    assert!(listed["files"].as_array().unwrap().is_empty(), "{listed}");

    for url in &rig.c.urls {
        calimero_node::testing::ignore_file_ids(url, true);
    }
    for file in [&mine, &theirs] {
        let e = key.apps().file_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "a leader that lists no files");
    }
    let listed: Value = wire(key.apps().files_list(&rig.app).await.unwrap());
    assert!(listed["files"].as_array().unwrap().is_empty(), "{listed}");
    for url in &rig.c.urls {
        calimero_node::testing::ignore_file_ids(url, false);
    }
}

/// The list the API answers keeps only the runs the key reaches, whatever the leader sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_run_list_is_filtered_again_by_the_api() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();
    let theirs = rig.start_run("empty", json!({}), json!({})).await;
    let mine = rig.capped_start(&key, &rig.app, "slow").await.unwrap();
    let _c = rig
        .alice
        .cancel_pipeline_run(&rig.app, &mine)
        .await
        .unwrap();
    for url in &rig.c.urls {
        calimero_node::testing::list_every_run(url, true);
    }
    let listed: Value = wire(key.pipeline_runs(&rig.app).await.unwrap());
    let ids: Vec<&str> = listed["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [mine.as_str()], "not {theirs}: {listed}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_by_an_api_key_needs_a_max_cost() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let unscoped = rig.key_client(json!({})).await.unwrap();
    let scoped = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let scoped = rig.key_client(scoped).await.unwrap();
    let required = (400, "MAX_COST_REQUIRED".to_owned());
    for key in [&unscoped, &scoped] {
        let e = key
            .start_pipeline_run(&rig.app, "slow", json!({}), json!({}))
            .await;
        assert_eq!(refused(e), required);
    }
    assert!(rig.runs().await.is_empty(), "the refusals logged nothing");

    // A person's start is not held to a cap, and an unscoped key still reaches every pipeline.
    let person = rig.start_run("slow", json!({}), json!({})).await;
    let capped = rig.capped_start(&unscoped, &rig.app, "empty").await;
    let _run = capped.unwrap();
    let _c = rig
        .alice
        .cancel_pipeline_run(&rig.app, &person)
        .await
        .unwrap();
    rig.ended(&person).await;
    let e = unscoped
        .retry_pipeline_run(&rig.app, &person, json!({}))
        .await;
    assert_eq!(refused(e), required, "a retry is a start");
    let _person = rig
        .alice
        .retry_pipeline_run(&rig.app, &person, json!({}))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_by_an_app_needs_a_max_cost() {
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
    assert_eq!(refusal(e).0, "MAX_COST_REQUIRED");
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_scope_names_its_apps_and_pipelines() {
    let mut rig = Rig::start(&[]).await;
    let app = rig.app.clone();
    let many: Vec<String> = (0..65).map(|i| format!("p{i}")).collect();
    for (body, why) in [
        (json!({ "pipelines": ["slow"] }), "no apps"),
        (
            json!({ "apps": [], "pipelines": ["slow"] }),
            "an empty app list",
        ),
        (json!({ "apps": [app], "pipelines": [] }), "no pipeline"),
        (json!({ "apps": [app], "pipelines": [""] }), "an empty name"),
        (
            json!({ "apps": [app], "pipelines": ["a".repeat(65)] }),
            "a long name",
        ),
        (json!({ "apps": [app], "pipelines": many }), "too many"),
        (
            json!({ "apps": [app], "pipelines": ["slow"], "methods": ["*"] }),
            "every method",
        ),
        (
            json!({ "apps": [app], "pipelines": ["slow"], "methods": ["__blob", "set"] }),
            "an app method",
        ),
    ] {
        let e = rig.key_client(body).await.map(|_| ());
        assert_eq!(refused(e), (400, "BAD_PIPELINE_SCOPE".to_owned()), "{why}");
    }
    let listed = rig.alice.auth().apikey_list().await.unwrap();
    assert!(listed.keys.is_empty(), "no refused key was made");
    let body = json!({ "apps": [app], "pipelines": ["slow"] });
    let _key = rig.key_client(body).await.unwrap();
    let listed: Value = wire(rig.alice.auth().apikey_list().await.unwrap());
    assert_eq!(listed["keys"][0]["pipelines"], json!(["slow"]), "{listed}");
}

/// A node of an earlier release would take a pipeline key as one for every method, so none is
/// made until the cluster version brings `pipelineKeyScope`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_waits_for_the_cluster_version() {
    let mut rig = Rig::start_with(&[], |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let req = Request::new(Method::POST, "auth/apikeys").json(body.clone());
    let e = rig.alice.transport().json(req).await;
    assert_eq!(
        refused(e),
        (409, "FEATURE_NOT_ACTIVE".to_owned()),
        "before the passkey is asked"
    );
    let _plain = rig.key_client(json!({})).await.unwrap();

    calimero_node::testing::advertise_cluster_version(&rig.c.urls[2], None);
    let _key = rig.key_client(body).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_ends_with_its_accounts_access_and_when_revoked() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let org: Value = wire(rig.alice.apps().get(&rig.app).await.unwrap());
    let org = org["org"].as_str().unwrap().to_owned();
    let (bob, mut bpk) = signed_up(&rig.c, 1, "bob").await;
    let invite = rig
        .alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut rig.pk))
        .await
        .unwrap();
    let _joined = bob.orgs().invite_redeem(&invite.token).await.unwrap();
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let req = Request::new(Method::POST, "auth/apikeys").json(body);
    let made = bob.transport().confirmed(req, &mut bpk).await.unwrap();
    let key = rig.c.client(2);
    key.use_api_key(made["key"].as_str().unwrap()).await;
    let run = rig.capped_start(&key, &rig.app, "slow").await.unwrap();

    let bob_id = bob.auth().me().await.unwrap().account_id;
    let _gone = rig
        .alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut rig.pk))
        .await
        .unwrap();
    let e = rig.capped_start(&key, &rig.app, "slow").await;
    assert_eq!(refused(e).0, 404, "a removed member's key starts");
    let e = key.pipeline_run(&rig.app, &run).await;
    assert_eq!(refused(e).0, 404, "a removed member's key reads");
    let e = key.cancel_pipeline_run(&rig.app, &run).await;
    assert_eq!(refused(e).0, 404, "a removed member's key cancels");

    let key_id = made["keyId"].as_str().unwrap();
    let _revoked = bob
        .auth()
        .apikey_revoke(key_id, Some(&mut bpk))
        .await
        .unwrap();
    let e = key.pipeline_runs(&rig.app).await;
    assert_eq!(refused(e).0, 401, "a revoked key");
    assert_eq!(rig.runs().await.len(), 1);
}
