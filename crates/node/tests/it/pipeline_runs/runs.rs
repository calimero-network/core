//! A run's steps and outputs: steps completing and failing, final outputs listed,
//! downloaded and published, the files a run may take, a leader killed mid-run, and who
//! may start, cancel or retry one.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_three_step_pipeline_completes() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    for step in ["a", "b", "c"] {
        assert_eq!(done["steps"][step]["status"], "succeeded", "{done}");
        let record = rig.record(&step_run(&done, step));
        assert_eq!(record.attempts.len(), 1, "one attempt for step {step}");
        assert_eq!(record.result_method, "");
        assert_eq!(
            record.compute_bundle.as_deref(),
            Some(sha256_hex(&rig.compute).as_str())
        );
    }
    let a_out = done["steps"]["a"]["outputs"][0]["id"].as_str().unwrap();
    let b = rig.record(&step_run(&done, "b"));
    assert_eq!(b.inputs.len(), 1);
    assert_eq!(b.inputs[0].id, a_out, "b ran on a's output");
    let b_result = done["steps"]["b"]["result"].clone();
    assert!(b_result.is_array(), "{done}");
    let c = rig.record(&step_run(&done, "c"));
    let args: Value = serde_json::from_slice(&c.args.0).unwrap();
    assert_eq!(
        args,
        json!({ "value": b_result }),
        "c's args saw b's result"
    );
    assert_eq!(done["steps"]["c"]["result"], b_result, "echo gave it back");
    assert_eq!(rig.all_records().len(), 3);
    let listed = rig.alice.pipeline_runs(&rig.app).await.unwrap();
    assert_eq!(listed["runs"][0]["id"], json!(run));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_output_is_downloaded_by_its_owner() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");

    let b_ref = &done["steps"]["b"]["outputs"][0];
    let b_out = rig
        .alice
        .export_file(&rig.app, b_ref["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(b_out.len(), INPUT_LEN);
    assert_eq!(b_ref["sha256"], json!(sha256_hex(&b_out)), "{b_ref}");
}

/// A client on node `node` holding a read-only key for the app.
async fn read_only_key(rig: &mut Rig, node: usize) -> Client {
    let key = rig
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "readOnly": true, "apps": [rig.app] })),
            Some(&mut rig.pk),
        )
        .await
        .map(|k| k.key)
        .unwrap();
    let client = rig.c.client(node);
    client.use_api_key(&key).await;
    client
}

fn listed_files(v: Value) -> Vec<String> {
    let mut ids: Vec<String> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

/// Only the files a pipeline's `outputs` name leave a run: its input and every other step's
/// output are neither listed nor exported by anyone, the starter and a read-only key included.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_runs_final_outputs_are_listed_and_exported() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    assert_eq!(
        listed_files(wire(rig.alice.apps().files_list(&rig.app).await.unwrap())),
        std::slice::from_ref(&file),
        "before a run binds it, the upload is listed"
    );
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let a_out = output_ids(&done, "a")[0].clone();
    let b_out = output_ids(&done, "b")[0].clone();

    let bob = member(&mut rig, 1, "bob").await;
    let key = read_only_key(&mut rig, 2).await;
    for (who, client) in [("starter", &rig.alice), ("member", &bob), ("key", &key)] {
        let listed = client.apps().files_list(&rig.app).await.map(wire).unwrap();
        assert_eq!(
            listed_files(listed),
            std::slice::from_ref(&b_out),
            "{who} lists"
        );
        for held in [&file, &a_out] {
            let e = client.export_file(&rig.app, held).await.unwrap_err();
            assert_eq!(e.code(), Some("NOT_FOUND"), "{who} exports {held}: {e}");
            let e = client
                .apps()
                .exports_segment(&rig.app, held, "0", None)
                .await
                .unwrap_err();
            assert_eq!(e.code(), Some("NOT_FOUND"), "{who} reads a segment: {e}");
        }
        let got = client.export_file(&rig.app, &b_out).await.unwrap();
        assert_eq!(got.len(), INPUT_LEN, "{who} exports the final output");
    }
}

/// What a start of `chain` over `docs` answers a client: its status and error code.
async fn start_over(client: &Client, app: &str, docs: &[&str]) -> (u16, String) {
    let req = Request::new(Method::POST, format!("apps/{app}/pipelines/chain/runs"))
        .json(json!({ "inputs": { "docs": docs }, "params": {} }));
    let resp = client.transport().send(req).await.unwrap();
    let status = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap();
    (
        status,
        body["error"].as_str().unwrap_or_default().to_owned(),
    )
}

/// A new run takes a file that may leave the app, or a held upload of its own, and nothing else:
/// not another run's intermediate output, not another member's upload a run holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_takes_only_files_that_leave_or_the_callers_own_held_upload() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let bob = member(&mut rig, 1, "bob").await;
    let mine = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [mine.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    let a_out = output_ids(&done, "a")[0].clone();
    let b_out = output_ids(&done, "b")[0].clone();
    let theirs = bob.upload_bytes(&rig.app, vec![6u8; 1000]).await.unwrap();
    let theirs = theirs["id"].as_str().unwrap().to_owned();
    assert_eq!(start_over(&bob, &rig.app, &[&theirs]).await.0, 200);

    let refused = |(status, code): (u16, String)| (status, code);
    let gone = (410, "INPUT_EXPIRED".to_owned());
    assert_eq!(
        refused(start_over(&bob, &rig.app, &[&a_out]).await),
        gone,
        "another run's intermediate"
    );
    assert_eq!(
        refused(start_over(&rig.alice, &rig.app, &[&a_out]).await),
        gone,
        "even its starter's"
    );
    assert_eq!(
        refused(start_over(&rig.alice, &rig.app, &[&theirs]).await),
        gone,
        "another member's upload"
    );
    assert_eq!(
        refused(start_over(&bob, &rig.app, &[&mine]).await),
        gone,
        "another member's upload, from the other side"
    );
    assert_eq!(
        start_over(&bob, &rig.app, &[&theirs]).await.0,
        200,
        "one's own upload again"
    );
    assert_eq!(
        start_over(&rig.alice, &rig.app, &[&mine]).await.0,
        200,
        "one's own upload again"
    );
    assert_eq!(
        start_over(&bob, &rig.app, &[&b_out]).await.0,
        200,
        "a final output leaves"
    );
    let again = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await;
    assert!(
        again.is_ok(),
        "a retry over one's own upload works: {again:?}"
    );
}

/// App code of the package cannot put a run's input or intermediate output behind a download:
/// publishing one is refused, a final output still publishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn app_code_publishes_a_final_output_and_no_other_file_of_a_run() {
    let rig = Rig::start_full(&[JOB_A], true, |_| {}).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let rig = &rig;
    let publish = |id: String| async move {
        rig.alice
            .apps()
            .call(
                &rig.app,
                "publish",
                Some(json!({ "output": id })),
                None,
                None,
            )
            .await
    };
    for held in [file, output_ids(&done, "a")[0].clone()] {
        let e = publish(held).await.unwrap_err();
        assert!(format!("{e:?}").contains("NOT_A_RUN_OUTPUT"), "{e:?}");
    }
    let blob = publish(output_ids(&done, "b")[0].clone()).await.unwrap();
    assert!(blob.result.is_string(), "{blob:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn killing_the_leader_mid_run_resumes_with_no_item_run_twice() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    rig.until("step b runs", async || {
        rig.run(&run).await["steps"]["b"]["status"] == "running"
    })
    .await;
    let old = rig.c.app_leader(&rig.app).unwrap();
    rig.c.stop(old).await;
    let alive = usize::from(old == 0);
    let alice = rig.c.client(alive);
    let mut pk = rig.pk;
    let _s = alice.sign_in(&mut pk).await.unwrap();
    let started = Instant::now();
    let done = loop {
        let v = alice.pipeline_run(&rig.app, &run).await;
        match v {
            Ok(v) if v["state"] != "running" => break v,
            _ => {}
        }
        assert!(
            started.elapsed() < WAIT,
            "the run did not end after the leader died"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert_eq!(done["state"], "succeeded", "{done}");
    let g = rig.c.nodes[alive]
        .as_ref()
        .unwrap()
        .node
        .hosted(&rig.app)
        .unwrap();
    let records = g.read_local(|m, _| m.runs_page(100, None).0);
    let mut ids: Vec<&str> = records.iter().map(|r| r.run.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![
            format!("{run}.a.0"),
            format!("{run}.b.0"),
            format!("{run}.c.0")
        ],
        "every step has exactly one run"
    );
    for r in &records {
        assert!(r.final_.is_some(), "{} has one final", r.run);
        assert!(r.attempts.len() <= 3);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_failed_step_marks_its_dependents_upstream_failed() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some bytes").await;
    let run = rig
        .start_run("broken", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["steps"]["a"]["status"], "failed", "{done}");
    assert_eq!(done["steps"]["a"]["reason"], "fuel", "{done}");
    assert_eq!(done["steps"]["b"]["status"], "upstreamFailed");
    assert_eq!(done["steps"]["c"]["status"], "upstreamFailed");
    assert_eq!(rig.all_records().len(), 1, "only the failed step ran");
}

/// A pipeline reads the app's sealed files and spends its payer's compute, so only those who may
/// handle the app's files start, cancel or retry one, even on a public app; anyone may read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_those_who_handle_the_apps_files_start_cancel_or_retry_a_pipeline() {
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
    let inputs = json!({ "docs": [doc] });
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;

    let e = bob
        .start_pipeline_run(&public, "chain", inputs.clone(), json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");

    let run = rig
        .alice
        .start_pipeline_run(&public, "chain", inputs, json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = bob.cancel_pipeline_run(&public, &run).await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let seen = bob.pipeline_run(&public, &run).await.unwrap();
    assert!(seen["steps"]["c"]["result"].is_null(), "{seen}");
    let _c = rig.alice.cancel_pipeline_run(&public, &run).await.unwrap();
    crate::harness::poll::eventually(
        Duration::from_secs(30),
        "the cancelled run ended",
        || async {
            let shown = bob.pipeline_run(&public, &run).await.unwrap();
            if shown["state"] == "running" {
                Err(shown)
            } else {
                Ok(())
            }
        },
    )
    .await;
    let e = bob
        .retry_pipeline_run(&public, &run, json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
}

/// An account that may not handle the app's files reads a run without its input files' sizes and
/// hashes, as it reads a compute run; the app's own handler still sees them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_hides_its_input_sizes_and_hashes_from_those_who_cannot_handle_files() {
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
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let run = rig
        .alice
        .start_pipeline_run(&public, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();

    let own = rig.alice.pipeline_run(&public, &run).await.unwrap();
    let held = own["inputFiles"][&doc].clone();
    assert_eq!(held["size"], json!(7), "{own}");
    assert_eq!(held["sha256"], json!(sha256_hex(b"private")), "{own}");

    let listed = bob.pipeline_runs(&public).await.unwrap();
    let seen = [
        bob.pipeline_run(&public, &run).await.unwrap(),
        listed["runs"][0].clone(),
    ];
    for seen in seen {
        assert_eq!(seen["id"], json!(run), "{seen}");
        let shown = &seen["inputFiles"][&doc];
        assert!(shown["size"].is_null(), "{seen}");
        assert!(shown["sha256"].is_null(), "{seen}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cancel_stops_a_running_pipeline() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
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
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "cancelled", "{done}");
    assert_eq!(done["steps"]["a"]["status"], "failed", "{done}");
    assert_eq!(done["steps"]["a"]["reason"], "cancelled", "{done}");
    assert_eq!(done["steps"]["b"]["status"], "cancelled", "{done}");
    assert_eq!(rig.all_records().len(), 1, "step b never started");
    // A cancel repeated after the run ended (a retry whose first answer was lost) still succeeds.
    let _again = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    assert_eq!(rig.run(&run).await["state"], "cancelled");
}
