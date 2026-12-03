//! Fan-outs: a step over many items, batches, `maxItems`, fail-fast, the job pools items
//! wait in, and a leader killed mid fan-out.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_over_many_items_with_a_few_failures_succeeds_with_failures() {
    let rig = Rig::start(&[JOB_A, JOB_A + 1, JOB_A + 2]).await;
    let bad = [7, 41, 88];
    let texts: Vec<String> = (0..100)
        .map(|i| {
            if bad.contains(&i) {
                format!("fail {i}")
            } else {
                format!("item {i}")
            }
        })
        .collect();
    let files = rig.uploads(&texts).await;
    let run = rig
        .start_run("lots", json!({ "docs": files }), json!({}))
        .await;
    let started = Instant::now();
    let mut most = 0;
    let done = loop {
        most = most.max(rig.active_runs());
        let v = rig.run(&run).await;
        if v["state"] != "running" {
            break v;
        }
        assert!(started.elapsed() < WAIT * 3, "the run did not end: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(done["state"], "succeededWithFailures", "{done}");
    assert_eq!(done["steps"]["each"]["status"], "succeeded", "{done}");
    assert_eq!(done["steps"]["each"]["failedItems"], 3, "{done}");
    assert_eq!(done["steps"]["each"]["fan"]["allowed"], 5);
    assert!(most <= 6, "at most maxParallel runs at once, saw {most}");
    let each = step_runs(&done, "each");
    assert_eq!(each.len(), 100);
    for (i, r) in each.iter().enumerate() {
        assert_eq!(r, &format!("{run}.each.{i}"));
        assert_eq!(
            rig.record(r).inputs[0].id,
            files[i],
            "item {i} is input {i}"
        );
    }
    let outputs = output_ids(&done, "each");
    assert_eq!(outputs.len(), 97);
    let all = rig.record(&step_run(&done, "all"));
    let collected: Vec<&str> = all.inputs.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        collected, outputs,
        "collect got 97 outputs (over 64) in item order"
    );
    assert_eq!(done["steps"]["all"]["status"], "succeeded", "{done}");
}

/// `maxParallel` asks for more runs than the one job node's places: the rest wait in the step,
/// not in the system queue, where a run ends `not-granted` once it waited out the queue timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_wider_than_its_pool_waits_in_the_step_not_the_queue() {
    let rig = Rig::start(&[JOB_A]).await;
    rig.short_queue_timeout();
    let texts: Vec<String> = (0..20).map(|i| format!("item {i}")).collect();
    let files = rig.uploads(&texts).await;
    let run = rig
        .start_run("lots", json!({ "docs": files }), json!({}))
        .await;
    let (done, queued) = rig.ended_queueing(&run).await;
    let outcomes: Vec<_> = rig.all_records().into_iter().map(|r| r.final_).collect();
    assert_eq!(done["state"], "succeeded", "{outcomes:?}");
    assert_eq!(done["steps"]["each"]["failedItems"], 0, "{done}");
    // One can wait while the places of runs that just ended are released.
    assert!(queued <= 1, "{queued} runs waited in the queue at once");
}

/// Two pipeline runs of one payer, idle on a pool with one place, take turns and both finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_fan_outs_of_one_payer_share_a_one_place_pool() {
    let mut rig = Rig::start(&[]).await;
    rig.short_queue_timeout();
    let pools = json!({ "pools": { "standard": { "runsPerNode": 1, "maxMemoryMib": 4096 } } });
    let ops = rig.c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = common::ops_signed(&ops, "ops/pools", pools).await.unwrap();
    let job = rig.c.start_job_node(JOB_A, |_| {}).await;
    rig.c
        .register_job_node_in(JOB_A, &job.url, Some("standard"))
        .await;
    rig.jobs.push(job);

    let texts: Vec<String> = (0..6).map(|i| format!("item {i}")).collect();
    let files = rig.uploads(&texts).await;
    let first = rig
        .start_run("lots", json!({ "docs": files }), json!({}))
        .await;
    let second = rig
        .start_run("lots", json!({ "docs": files }), json!({}))
        .await;
    for run in [first, second] {
        let done = rig.ended(&run).await;
        assert_eq!(done["state"], "succeeded", "{done}");
    }
    let not_granted = FinalOutcome::Failed {
        reason: FailedReason::NotGranted,
    };
    let records = rig.all_records();
    assert!(
        !records
            .iter()
            .any(|r| r.final_.as_ref().is_some_and(|f| f.outcome == not_granted)),
        "{records:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn batch_groups_items_into_fewer_runs() {
    let rig = Rig::start(&[JOB_A, JOB_A + 1]).await;
    let texts: Vec<String> = (0..10).map(|i| format!("item {i}")).collect();
    let files = rig.uploads(&texts).await;
    let run = rig
        .start_run("batched", json!({ "docs": files }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let runs = step_runs(&done, "each");
    let sizes: Vec<usize> = runs.iter().map(|r| rig.record(r).inputs.len()).collect();
    assert_eq!(sizes, [4, 4, 2]);
    let first: Vec<String> = rig
        .record(&runs[0])
        .inputs
        .iter()
        .map(|i| i.id.clone())
        .collect();
    assert_eq!(first, files[..4]);
    assert_eq!(done["steps"]["each"]["fan"]["batch"], 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_list_skips_the_step() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("empty", json!({}), json!({})).await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["steps"]["none"]["status"], "succeeded");
    assert_eq!(done["steps"]["each"]["status"], "skipped", "{done}");
    assert_eq!(rig.all_records().len(), 1, "only `none` ran");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn more_items_than_max_items_fails_before_any_item_runs() {
    let rig = Rig::start(&[JOB_A]).await;
    let files = rig
        .uploads(&["a".to_owned(), "b".to_owned(), "c".to_owned()])
        .await;
    let run = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["steps"]["each"]["reason"], "TOO_MANY_ITEMS", "{done}");
    assert!(rig.all_records().is_empty(), "no item ran");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn fail_fast_cancels_the_rest_of_the_run() {
    let rig = Rig::start(&[JOB_A, JOB_A + 1]).await;
    let run = rig.start_run("eager", json!({}), json!({})).await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["steps"]["bad"]["status"], "failed", "{done}");
    assert_eq!(done["steps"]["bad"]["reason"], "fuel", "{done}");
    assert_eq!(done["steps"]["slow"]["status"], "failed", "{done}");
    assert_eq!(done["steps"]["slow"]["reason"], "cancelled", "{done}");
    assert_eq!(done["steps"]["later"]["status"], "cancelled", "{done}");
    let slow = rig.record(&step_run(&done, "slow"));
    assert_eq!(slow.state, calimero_node::component::RunState::Cancelled);
    assert!(rig.all_records().iter().all(|r| r.final_.is_some()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_whose_definition_is_gone_fails() {
    use calimero_node::component::PipelineStartEntry;
    use calimero_node::node::CallRequest;
    use calimero_node::types::Caller;
    let rig = Rig::start(&[JOB_A]).await;
    let entry = PipelineStartEntry {
        id: "gone1".into(),
        pipeline: "chain".into(),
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
        usage: None,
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
    assert!(a.error.is_null(), "{a:?}");
    let done = rig.ended("gone1").await;
    assert_eq!(done["state"], "failed", "{done}");
    for step in ["a", "b"] {
        assert_eq!(done["steps"][step]["status"], "failed", "{done}");
        assert_eq!(
            done["steps"][step]["reason"], "PIPELINE_UNAVAILABLE",
            "{done}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn killing_the_leader_mid_fan_out_creates_no_run_index_twice() {
    let mut rig = Rig::start(&[JOB_A, JOB_A + 1]).await;
    let texts: Vec<String> = (0..12).map(|i| format!("item {i}")).collect();
    let files = rig.uploads(&texts).await;
    let run = rig
        .start_run("resume", json!({ "docs": files }), json!({}))
        .await;
    rig.until("some items ran", async || {
        rig.run(&run).await["steps"]["each"]["runs"]
            .as_array()
            .is_some_and(|r| r.len() >= 4)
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
        if let Ok(v) = alice.pipeline_run(&rig.app, &run).await {
            if v["state"] != "running" {
                break v;
            }
        }
        assert!(
            started.elapsed() < WAIT * 3,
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
    let mut ids: Vec<String> = records.iter().map(|r| r.run.clone()).collect();
    ids.sort();
    let mut want: Vec<String> = (0..12).map(|i| format!("{run}.each.{i}")).collect();
    want.push(format!("{run}.all.0"));
    want.sort();
    assert_eq!(ids, want, "every index exactly once");
    assert_eq!(output_ids(&done, "each").len(), 12);
    for r in &records {
        assert!(r.final_.is_some(), "{} has one final", r.run);
    }
}

async fn two_pools(rig: &mut Rig, extra: &[(u64, &str, Option<&str>)]) {
    let pools = json!({ "pools": {
        "standard": { "runsPerNode": 2, "maxMemoryMib": 2048 },
        "big": { "runsPerNode": 2, "maxMemoryMib": 4096 },
    } });
    let ops = rig.c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = common::ops_signed(&ops, "ops/pools", pools).await.unwrap();
    let mut nodes = vec![(JOB_A, "standard", None), (JOB_B, "big", None)];
    nodes.extend_from_slice(extra);
    for (id, pool, release) in nodes {
        let job = rig
            .c
            .start_job_node(id, |cfg| {
                if let Some(release) = release {
                    cfg.release = release.into();
                }
            })
            .await;
        rig.c.register_job_node_in(id, &job.url, Some(pool)).await;
        rig.jobs.push(job);
    }
}

/// A step's `pool` places its runs on that pool's job nodes; a step without one keeps the pool its
/// memory caps choose.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_steps_pool_places_its_runs_on_that_pools_job_node() {
    let mut rig = Rig::start_with(&[], |cfg| cfg.release = "1.0.0".into()).await;
    two_pools(&mut rig, &[]).await;

    let file = rig.upload(&vec![7u8; 4096]).await;
    let run = rig
        .start_run("placed", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    for (step, node, pool) in [("named", JOB_B, Some("big")), ("plain", JOB_A, None)] {
        let record = rig.record(&step_run(&done, step));
        let placed = record.attempts.last().map(|a| a.node);
        assert_eq!(placed, Some(node), "{step}: ran on {placed:?}");
        assert_eq!(record.pool.as_deref(), pool, "{step}");
    }
}

/// While a node runs an older release, which would drop the field, a step's named pool does not place
/// its runs: they go where their memory caps put them, not to the named pool's job node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_named_pool_waits_until_every_node_runs_this_release() {
    let mut rig = Rig::start_with(&[], |cfg| cfg.release = "1.0.0".into()).await;
    two_pools(&mut rig, &[(6, "standard", Some("0.9.0"))]).await;
    let file = rig.upload(&vec![7u8; 4096]).await;
    let run = rig
        .start_run("placed", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let record = rig.record(&step_run(&done, "named"));
    assert_eq!(record.pool.as_deref(), Some("big"));
    let placed = record.attempts.last().map(|a| a.node);
    assert_ne!(
        placed,
        Some(JOB_B),
        "placed by memory, not by the named pool"
    );
}
