//! Starting a run across upgrades and leader changes: the release a run keeps, every node
//! on this release, stable refusal codes, and a start while the leader moves or is gone.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_started_on_v1_keeps_running_v1_after_an_upgrade_to_v2() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let v2 = calimero_app_build::with_abi(&rig.compute, &{
        let mut abi = calimero_app_build::abi_of(&rig.compute).unwrap().unwrap();
        abi["build"] = json!(2);
        abi
    })
    .unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let _installed = rig
        .alice
        .packages()
        .upload(
            mpk_with_pipelines(
                "com.test.job",
                "2.0.0",
                None,
                Some(&v2),
                &[("pipelines/chain.yaml", CHAIN)],
                &key,
            ),
            None,
        )
        .await
        .unwrap();
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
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
    let now = rig.leader().app(&rig.app).await.unwrap();
    assert_eq!(
        now.compute_bundle,
        Some(sha256_hex(&v2)),
        "the app runs v2 now"
    );
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["version"], "1.0.0");
    let v1 = sha256_hex(&rig.compute);
    assert_eq!(done["computeBundle"], json!(v1));
    for step in ["a", "b", "c"] {
        let record = rig.record(&step_run(&done, step));
        assert_eq!(
            record.compute_bundle.as_deref(),
            Some(v1.as_str()),
            "step {step}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn starting_needs_every_node_on_this_release() {
    let mut c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let compute = common::components("fixture-compute")
        .compute
        .expect("a compute component");
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let _installed = alice
        .packages()
        .upload(
            mpk_with_pipelines(
                "com.test.job",
                "1.0.0",
                None,
                Some(&compute),
                &[("pipelines/chain.yaml", CHAIN)],
                &key,
            ),
            None,
        )
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "job", "package": "com.test.job", "version": "1.0.0" }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let file = loop {
        match alice.upload_bytes(&app, b"bytes".to_vec()).await {
            Ok(up) => break up["id"].as_str().unwrap().to_owned(),
            Err(e) if e.code() == Some("FILES_UNAVAILABLE") => {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Err(e) => panic!("upload failed: {e}"),
        }
    };
    // Node 3 falls behind the release the other nodes run.
    c.restart(2, |cfg| cfg.release = "0.9.0".into()).await;
    let started = Instant::now();
    let mut began = 0;
    let refused = loop {
        let tried = alice
            .start_pipeline_run(&app, "chain", json!({ "docs": [file] }), json!({}))
            .await;
        match tried {
            Err(e) => break e,
            Ok(_) => began += 1,
        }
        assert!(started.elapsed() < Duration::from_secs(60), "never refused");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert_eq!(refused.code(), Some("CLUSTER_NOT_UPGRADED"), "{refused}");
    let listed = alice.pipeline_runs(&app).await.unwrap();
    assert_eq!(
        listed["runs"].as_array().unwrap().len(),
        began,
        "the refusal logged nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_is_refused_with_a_stable_code() {
    let rig = Rig::start(&[]).await;
    let file = rig.upload(b"some bytes").await;
    let rig = &rig;
    let code =
        |r: Result<Value, Box<calimero_client::Error>>| r.unwrap_err().code().map(str::to_owned);
    let start = |name: &'static str, inputs: Value, params: Value| async move {
        rig.alice
            .start_pipeline_run(&rig.app, name, inputs, params)
            .await
            .map_err(Box::new)
    };
    let docs = json!({ "docs": [file] });
    assert_eq!(
        code(start("ghost", docs.clone(), json!({})).await),
        Some("NO_SUCH_PIPELINE".into())
    );
    assert_eq!(
        code(start("broken", json!({}), json!({})).await),
        Some("BAD_INPUTS".into()),
        "an input left unbound"
    );
    assert_eq!(
        code(start("broken", json!({ "docs": [file, file, file] }), json!({})).await),
        Some("BAD_INPUTS".into()),
        "past maxItems"
    );
    assert_eq!(
        code(start("broken", json!({ "docs": ["ab".repeat(32)] }), json!({})).await),
        Some("INPUT_EXPIRED".into()),
        "a file the app does not hold"
    );
    assert_eq!(
        code(start("broken", docs.clone(), json!({ "rounds": 9 })).await),
        Some("BAD_PARAMS".into())
    );
    assert_eq!(
        code(start("broken", docs.clone(), json!({ "other": 1 })).await),
        Some("BAD_PARAMS".into())
    );
    // With no job node, runs stay running: the app holds only so many at once.
    for _ in 0..MAX_ACTIVE_PIPELINE_RUNS {
        let _run = rig.start_run("broken", docs.clone(), json!({})).await;
    }
    assert_eq!(
        code(start("broken", docs, json!({})).await),
        Some("TOO_MANY_PIPELINE_RUNS".into())
    );
}

/// A start sent while the app's leader stops still finds its uploaded input on the new leader instead
/// of answering it expired.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_while_the_apps_leader_changes_finds_its_uploaded_file() {
    let mut rig = Rig::start(&[]).await;
    let file = rig.upload(b"some bytes").await;
    let old = rig.c.app_leader(&rig.app).unwrap();
    let alice = rig.c.client(usize::from(old == 0));
    let mut pk = rig.pk;
    let _s = alice.sign_in(&mut pk).await.unwrap();
    // A start of no pipeline is refused after this node learned every node's release.
    let ghost = alice
        .start_pipeline_run(&rig.app, "ghost", json!({}), json!({}))
        .await;
    assert_eq!(ghost.unwrap_err().code(), Some("NO_SUCH_PIPELINE"));
    let stopping = tokio::spawn(rig.c.nodes[old].take().unwrap().stop());
    let started = alice
        .start_pipeline_run(&rig.app, "broken", json!({ "docs": [file] }), json!({}))
        .await;
    stopping.await.unwrap();
    assert!(started.is_ok(), "{started:?}");
}

/// A start while the app has no leader answers `503 UNAVAILABLE`, not `INPUT_EXPIRED`: an input the
/// leader cannot be asked about is not a forgotten one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_while_the_app_has_no_leader_is_unavailable_not_expired() {
    let mut rig = Rig::start_with(&[], |cfg| cfg.replicas = 1).await;
    let file = rig.upload(b"some bytes").await;
    let only = rig.c.app_leader(&rig.app).unwrap();
    let alice = rig.c.client(usize::from(only == 0));
    let mut pk = rig.pk;
    let _s = alice.sign_in(&mut pk).await.unwrap();
    // A start of no pipeline is refused after this node learned every node's release.
    let ghost = alice
        .start_pipeline_run(&rig.app, "ghost", json!({}), json!({}))
        .await;
    assert_eq!(ghost.unwrap_err().code(), Some("NO_SUCH_PIPELINE"));
    rig.c.stop(only).await;
    // One request, as the node answers it: the client would retry this 503 with its key.
    let req = Request::new(
        Method::POST,
        format!("apps/{}/pipelines/broken/runs", rig.app),
    )
    .json(json!({ "inputs": { "docs": [file] } }));
    let asked = Instant::now();
    let started = alice.transport().json(req).await;
    assert_eq!(started.unwrap_err().code(), Some("UNAVAILABLE"));
    assert!(
        asked.elapsed() < Duration::from_secs(10),
        "{:?}",
        asked.elapsed()
    );
}
