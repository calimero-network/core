//! Runs an app starts, reads and cancels on the pipeline app linked to it: which apps may,
//! their own runs only, idempotency keys and reruns of the calling method.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_starts_reads_and_cancels_runs_of_its_linked_pipeline_app() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let file = rig.upload(b"some document").await;

    let run = rig
        .app_start(&site, "chain", json!({ "docs": [file] }), None)
        .await
        .unwrap();
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["caller"], json!({ "kind": "app", "app": site }));
    let seen = rig.app_get(&site, &run).await.unwrap();
    assert_eq!(seen["state"], "succeeded", "{seen}");
    assert_eq!(
        seen["steps"]["c"]["result"], done["steps"]["c"]["result"],
        "the app reads what its run answered"
    );
    assert!(!seen["steps"]["c"]["result"].is_null(), "{seen}");

    let slow = rig.app_start(&site, "slow", json!({}), None).await.unwrap();
    rig.app_cancel(&site, &slow).await.unwrap();
    let cancelled = rig.ended(&slow).await;
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_linked_app_of_the_organization_uses_a_pipeline_apps_runs() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    let e = rig.app_start(&site, "slow", json!({}), None).await;
    assert_eq!(refusal(e.unwrap_err()).0, "FORBIDDEN", "never linked");
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");

    let other_org = rig.alice.orgs().create("other org", None, None).await;
    let other_org = serde_json::to_value(other_org.unwrap()).unwrap()["orgId"].clone();
    let outsider = rig
        .alice
        .apps()
        .create(typed(json!({
            "name": "outsider", "package": CALLER, "version": "1.0.0", "org": other_org
        })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let e = rig.app_start(&outsider, "slow", json!({}), None).await;
    let (_, message) = refusal(e.unwrap_err());
    assert_eq!(message, "no such app in this organization");

    rig.link(&site).await;
    let run = rig.app_start(&site, "slow", json!({}), None).await.unwrap();
    let _row = rig
        .alice
        .apps()
        .unlink(&site, "jobs", Some(&mut rig.pk))
        .await
        .unwrap();
    let e = rig.app_start(&site, "slow", json!({}), None).await;
    assert_eq!(refusal(e.unwrap_err()).0, "FORBIDDEN", "unlinked: start");
    let e = rig.app_get(&site, &run).await;
    assert_eq!(refusal(e.unwrap_err()).0, "FORBIDDEN", "unlinked: read");
    let e = rig.app_cancel(&site, &run).await;
    assert_eq!(refusal(e.unwrap_err()).0, "FORBIDDEN", "unlinked: cancel");
    assert_eq!(rig.run(&run).await["state"], "running");
    assert_eq!(rig.runs().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_runs_the_pipeline_app_created_with_it() {
    let mut rig = Rig::start(&[]).await;
    let jobs = json!({ "package": "com.test.job", "range": "^1", "version": "1.0.0" });
    let made = rig.app_using("com.test.suite", jobs, "suite").await;
    let suite = made["appId"].as_str().unwrap().to_owned();
    rig.app = made["links"]["jobs"].as_str().unwrap().to_owned();
    let run = rig
        .app_start(&suite, "slow", json!({}), None)
        .await
        .unwrap();
    let seen = rig.app_get(&suite, &run).await.unwrap();
    assert_eq!(seen["caller"], json!({ "kind": "app", "app": suite }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_reads_and_cancels_only_its_own_runs() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let shop = rig.calling_app("shop").await;
    rig.link(&shop).await;
    let by_alice = rig.start_run("slow", json!({}), json!({})).await;
    let by_shop = rig.app_start(&shop, "slow", json!({}), None).await.unwrap();
    for run in [&by_alice, &by_shop, &"nope".to_owned()] {
        let e = rig.app_get(&site, run).await;
        assert_eq!(refusal(e.unwrap_err()).0, "NOT_FOUND", "read {run}");
        let e = rig.app_cancel(&site, run).await;
        assert_eq!(refusal(e.unwrap_err()).0, "NOT_FOUND", "cancel {run}");
    }
    for run in [&by_alice, &by_shop] {
        let seen = rig.run(run).await;
        assert_eq!(seen["cancelRequested"], false, "{seen}");
    }
}

/// A view reaches no start or cancel: either would log an entry on the pipeline app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_view_neither_starts_nor_cancels_a_run() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let run = rig.app_start(&site, "slow", json!({}), None).await.unwrap();
    for method in ["pipeline.start", "pipeline.cancel"] {
        let args = json!({ "app": rig.app, "method": method, "run": run });
        let e = rig
            .alice
            .apps()
            .view(&site, "viewWithRun", Some(args), None, None)
            .await
            .unwrap_err();
        assert_eq!(refusal(e).0, "BAD_PIPELINE_CALL", "{method}");
    }
    assert_eq!(rig.run(&run).await["cancelRequested"], false);
    assert_eq!(rig.runs().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_passes_only_files_the_pipeline_app_holds() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let own = rig.alice.upload_bytes(&site, b"the site's".to_vec()).await;
    let own = own.unwrap()["id"].clone();
    let e = rig
        .app_start(&site, "chain", json!({ "docs": [own] }), None)
        .await;
    let (code, message) = refusal(e.unwrap_err());
    assert_eq!(code, "INPUT_EXPIRED");
    assert!(
        message.contains("an app cannot pass its own files"),
        "{message}"
    );
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_idempotency_key_is_its_own() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let shop = rig.calling_app("shop").await;
    rig.link(&shop).await;
    // A file a run took in is held, and only its uploader names it again: each start gets its own.
    let fresh = async |text: &[u8]| json!({ "docs": [rig.upload(text).await] });
    let docs = fresh(b"the site's document").await;
    let person = rig
        .alice
        .start_pipeline_run_with(
            &rig.app,
            "chain",
            json!({ "inputs": fresh(b"the person's document").await, "idempotencyKey": "k" }),
        )
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let start = async |app: &str| rig.app_start(app, "chain", docs.clone(), Some("k")).await;
    let first = start(&site).await.unwrap();
    assert_eq!(start(&site).await.unwrap(), first, "the same app, again");
    let other = rig
        .app_start(
            &shop,
            "chain",
            fresh(b"the shop's document").await,
            Some("k"),
        )
        .await
        .unwrap();
    assert!(first != person && other != person && first != other);

    let changed = rig.upload(b"another document").await;
    let e = rig
        .app_start(&site, "chain", json!({ "docs": [changed] }), Some("k"))
        .await;
    assert_eq!(refusal(e.unwrap_err()).0, "IDEMPOTENCY_KEY_REUSED");

    let keyless = async |text: &[u8]| {
        rig.app_start(&site, "chain", fresh(text).await, None)
            .await
            .unwrap()
    };
    assert_ne!(
        keyless(b"one").await,
        keyless(b"two").await,
        "two calls without a key are two runs"
    );
    assert_eq!(rig.runs().await.len(), 5);
}

/// A calling run that timed out after its start is not logged, so a retry runs it again: it
/// must answer the run already started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_rerun_of_the_calling_method_answers_the_run_it_started() {
    let mut rig = Rig::start_with(&[], |cfg| {
        // The wall clock ends the stalled run, never its fuel.
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let call = |stall: bool| {
        let args = json!({
            "app": rig.app, "pipeline": "slow", "inputs": {}, "stall": stall,
            "maxCost": AMPLE_COST.to_string()
        });
        let (apps, site) = (rig.alice.apps(), &site);
        async move {
            apps.call(site, "pipelineStart", Some(args), Some("once"), None)
                .await
        }
    };
    let e = call(true).await.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    let started = rig.runs().await;
    assert_eq!(started.len(), 1, "the stalled run had started its run");
    let again = call(false).await.unwrap().result;
    assert_eq!(again, started[0]["id"]);
    assert_eq!(rig.runs().await.len(), 1);
}

/// The start entry names an app as its caller only from the cluster version that brings
/// `pipelineAppCaller`; a person's start is not held back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_start_waits_for_the_cluster_version() {
    let mut rig = Rig::start_with(&[], |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let e = rig.app_start(&site, "slow", json!({}), None).await;
    let (code, message) = refusal(e.unwrap_err());
    assert_eq!(code, "FEATURE_NOT_ACTIVE", "{message}");
    assert!(
        message.contains("pipelineAppCaller needs cluster version 1.0.0-rc.40"),
        "{message}"
    );
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
    let _person = rig.start_run("slow", json!({}), json!({})).await;

    calimero_node::testing::advertise_cluster_version(&rig.c.urls[2], None);
    let _run = rig.app_start(&site, "slow", json!({}), None).await.unwrap();
    assert_eq!(rig.runs().await.len(), 2);
}
