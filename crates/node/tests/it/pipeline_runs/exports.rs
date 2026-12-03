//! Run exports: one export of a run's final outputs, rate limited, and who may export.

use super::*;

/// `POST .../pipeline-runs/{run}/export` as `client`: the status and the answer.
async fn export_run(client: &Client, app: &str, run: &str) -> (u16, Value) {
    let path = format!("apps/{app}/pipeline-runs/{run}/export");
    let req = Request::new(Method::POST, path);
    let resp = client.transport().send(req).await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

/// How many single-file exports of `id` the node answers before it refuses one.
async fn single_exports_left(client: &Client, app: &str, id: &str) -> usize {
    for n in 0..60 {
        if let Err(e) = client.apps().exports_export(app, id, None).await {
            assert_eq!(e.code(), Some("TOO_MANY_EXPORTS"), "{e}");
            return n;
        }
    }
    panic!("single exports are never refused");
}

/// The ids of the files an export of a run answers, sorted.
fn exported_ids(answer: &Value) -> Vec<String> {
    let files = answer["files"].as_array().unwrap();
    let mut ids: Vec<String> = files
        .iter()
        .map(|f| f["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

/// A run's outputs leave under one export, cached ones included, however many there are: a run with
/// more of them than an account may export one by one in a minute can be taken out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_runs_outputs_are_one_export_however_many_there_are() {
    let rig = Rig::start(&[JOB_A]).await;
    let docs: Vec<String> = (0..31).map(|i| format!("document {i}")).collect();
    let files = rig.uploads(&docs).await;
    let mut runs = Vec::new();
    for _ in 0..2 {
        let run = rig
            .start_run("lots", json!({ "docs": files }), json!({}))
            .await;
        let done = rig.ended(&run).await;
        assert_eq!(done["state"], "succeeded", "{done}");
        runs.push((run, done));
    }
    assert!(cached(&runs[1].1, "each"), "{}", runs[1].1);
    for (run, done) in &runs {
        let mut made = output_ids(done, "each");
        made.extend(output_ids(done, "all"));
        made.sort();
        assert_eq!(made.len(), 32, "{done}");
        let (status, answer) = export_run(&rig.alice, &rig.app, run).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(exported_ids(&answer), made);
    }
    let left = single_exports_left(&rig.alice, &rig.app, &output_ids(&runs[0].1, "all")[0]).await;
    assert!(
        left >= 28,
        "two run exports spent more than two: {left} left"
    );
}

/// A run export hands out only the files of the steps `outputs` names; step `a` of the chain is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_export_holds_back_the_files_the_pipeline_does_not_name() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"one input").await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let mut finals = output_ids(&done, "b");
    finals.extend(output_ids(&done, "c"));
    finals.sort();
    let (status, answer) = export_run(&rig.alice, &rig.app, &run).await;
    assert_eq!(status, 200, "{answer}");
    let got = exported_ids(&answer);
    assert_eq!(got, finals, "{answer}");
    let held = output_ids(&done, "a");
    assert!(!held.is_empty(), "{done}");
    assert!(held.iter().all(|id| !got.contains(id)), "{answer}");
}

/// A run export takes one export of the account's budget, which single-file exports share.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn exports_of_a_run_are_rate_limited() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"one input").await;
    let run = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    let mut answered = 0;
    loop {
        let (status, answer) = export_run(&rig.alice, &rig.app, &run).await;
        if status != 200 {
            assert_eq!(
                (status, answer["error"].as_str()),
                (429, Some("TOO_MANY_EXPORTS")),
                "{answer}"
            );
            break;
        }
        answered += 1;
        assert!(answered <= 45, "run exports are never refused");
    }
    assert!(answered >= 20, "stopped after {answered}");
    let left = single_exports_left(&rig.alice, &rig.app, &output_ids(&done, "each")[0]).await;
    assert!(left <= 5, "single exports have their own budget: {left}");
}

/// A run's outputs are exported only to those who may read the run and handle the app's files,
/// and only through the app the run belongs to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_those_who_may_read_a_run_and_its_files_export_it() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let public = rig
        .alice
        .apps().create(typed(json!({ "name": "open", "package": "com.test.job", "version": "1.0.0", "grants": [{ "kind": "anyone" }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let file = rig.upload(b"private").await;
    let run = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    let out = output_ids(&done, "each")[0].clone();
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let anonymous = rig.c.client(2);

    let doc = rig
        .alice
        .upload_bytes(&public, b"private".to_vec())
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let open_run = rig
        .alice
        .start_pipeline_run(&public, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _c = rig
        .alice
        .cancel_pipeline_run(&public, &open_run)
        .await
        .unwrap();

    // An `anyone` grant lets bob reach the app and read the run, not take its files.
    assert!(bob.pipeline_run(&public, &open_run).await.is_ok());
    for (who, client, app, run, want) in [
        ("a stranger", &bob, &public, &open_run, (403, "FORBIDDEN")),
        ("an outsider", &bob, &rig.app, &run, (404, "NOT_FOUND")),
        (
            "nobody",
            &anonymous,
            &rig.app,
            &run,
            (401, "UNAUTHENTICATED"),
        ),
        (
            "another app's run",
            &rig.alice,
            &public,
            &run,
            (404, "NOT_FOUND"),
        ),
    ] {
        let (status, answer) = export_run(client, app, run).await;
        assert_eq!(
            (status, answer["error"].as_str()),
            (want.0, Some(want.1)),
            "{who}: {answer}"
        );
    }

    // A key that may export single files but not read the app's runs gets no run's outputs, and
    // neither does a key for another app.
    let scoped = [
        json!({ "label": "files only", "methods": ["__blob"] }),
        json!({ "label": "another app", "apps": [public] }),
    ];
    for body in scoped {
        let key = rig
            .alice
            .auth()
            .apikey_create(typed(body.clone()), Some(&mut rig.pk))
            .await
            .unwrap()
            .key;
        let client = rig.c.client(0);
        client.use_api_key(&key).await;
        let (status, answer) = export_run(&client, &rig.app, &run).await;
        assert_eq!(
            (status, answer["error"].as_str()),
            (403, Some("FORBIDDEN")),
            "{body}: {answer}"
        );
        let reads_runs = client.pipeline_run(&rig.app, &run).await.is_ok();
        assert!(!reads_runs, "{body} reads the run");
        if body["methods"].is_array() {
            assert!(client.export_file(&rig.app, &out).await.is_ok(), "{body}");
        }
    }

    // A revoked key is refused.
    let made = rig
        .alice
        .auth()
        .apikey_create(typed(json!({ "label": "gone" })), Some(&mut rig.pk))
        .await
        .unwrap();
    let revoked = rig.c.client(0);
    revoked.use_api_key(&made.key).await;
    assert_eq!(export_run(&revoked, &rig.app, &run).await.0, 200);
    let _r = rig
        .alice
        .auth()
        .apikey_revoke(&made.key_id, Some(&mut rig.pk))
        .await
        .unwrap();
    let (status, answer) = export_run(&revoked, &rig.app, &run).await;
    assert_eq!(status, 401, "a revoked key: {answer}");
}

/// A member of the app's organization exports a run another member started, until removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_member_exports_a_run_until_removed() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let org = rig
        .alice
        .orgs()
        .create("Docs", None, None)
        .await
        .unwrap()
        .org_id;
    let app = rig
        .alice
        .apps()
        .create(typed(
            json!({ "name": "shared", "package": "com.test.job", "version": "1.0.0", "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let doc = rig
        .alice
        .upload_bytes(&app, b"shared".to_vec())
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = rig
        .alice
        .start_pipeline_run(&app, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _c = rig.alice.cancel_pipeline_run(&app, &run).await.unwrap();
    rig.until("the cancelled run ended", async || {
        rig.alice.pipeline_run(&app, &run).await.unwrap()["state"] != "running"
    })
    .await;
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let invite = rig
        .alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut rig.pk))
        .await
        .unwrap()
        .token;
    let _joined = bob.orgs().invite_redeem(&invite).await.unwrap();
    let (status, answer) = export_run(&bob, &app, &run).await;
    assert_eq!(status, 200, "a member: {answer}");

    let account = bob.auth().me().await.unwrap().account_id;
    let _r = rig
        .alice
        .orgs()
        .remove_member(&org, &account, Some(&mut rig.pk))
        .await
        .unwrap();
    let (status, answer) = export_run(&bob, &app, &run).await;
    assert_eq!(
        (status, answer["error"].as_str()),
        (404, Some("NOT_FOUND")),
        "a removed member: {answer}"
    );
}

/// Only an ended run is exported: a running one answers `RUN_NOT_ENDED`, never some of its files.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_running_run_is_not_exported_yet() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let (status, answer) = export_run(&rig.alice, &rig.app, &run).await;
    assert_eq!(
        (status, answer["error"].as_str()),
        (409, Some("RUN_NOT_ENDED")),
        "{answer}"
    );
    let _c = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    let _done = rig.ended(&run).await;
    let (status, answer) = export_run(&rig.alice, &rig.app, &run).await;
    assert_eq!(status, 200, "{answer}");
}
