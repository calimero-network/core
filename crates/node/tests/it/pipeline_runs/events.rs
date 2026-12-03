//! Run events: a subscriber sees every step move, never results or file ids, and loses
//! the stream with its access or its app.

use super::*;

/// Every event of a run's stream, with its raw text, until the stream closes.
async fn watch_all(c: &Client, app: &str, run: &str) -> Vec<PipelineEvent> {
    use futures_util::StreamExt as _;
    let events = c.pipeline_run_events(app, run).await.unwrap();
    tokio::time::timeout(WAIT, Box::pin(events).collect::<Vec<_>>())
        .await
        .expect("the stream closed after the run ended")
}

/// A run's event stream opens with a snapshot, shows every step's moves and ends with `end`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_subscriber_sees_every_step_move_and_the_end() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let events = watch_all(&rig.alice, &rig.app, &run).await;
    assert!(
        matches!(events.first(), Some(PipelineEvent::Snapshot(_))),
        "{events:?}"
    );
    let Some(PipelineEvent::End(end)) = events.last() else {
        panic!("the stream ends with `end`: {events:?}");
    };
    assert_eq!(end.state, "succeeded");
    for step in ["a", "b", "c"] {
        let reached = events.iter().any(|e| match e {
            PipelineEvent::Step(s) => s.step == step && s.status == "succeeded",
            PipelineEvent::Snapshot(s) => s
                .steps
                .iter()
                .any(|x| x.step == step && x.status == "succeeded"),
            _ => false,
        });
        assert!(reached, "step {step} reached succeeded: {events:?}");
    }
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, PipelineEvent::End(_)))
            .count(),
        1
    );
}

/// A run's events carry progress only: no step result and no input or output file id reaches a
/// subscriber.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn events_never_carry_results_or_file_ids() {
    use futures_util::StreamExt as _;
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    let mut secrets = vec![file];
    for step in ["a", "b", "c"] {
        secrets.extend(output_ids(&done, step));
        let result = done["steps"][step]["result"].to_string();
        if result != "null" {
            secrets.push(result);
        }
    }
    assert!(
        secrets.len() > 2,
        "the run made outputs and results: {done}"
    );
    // The raw frames are read through the sealed client's generic stream, not the typed one.
    let raw = rig
        .alice
        .apps()
        .pipelines_get(&rig.app, &run)
        .await
        .map(wire)
        .unwrap();
    assert!(
        raw.to_string().contains(&secrets[1]),
        "the run view does carry them"
    );
    let events = rig.alice.pipeline_run_events(&rig.app, &run).await.unwrap();
    let text = Box::pin(events)
        .map(|e| format!("{}{}", e.name(), e.data()))
        .collect::<Vec<_>>()
        .await
        .join("\n");
    assert!(text.contains("snapshot"), "{text}");
    for s in &secrets {
        assert!(
            !text.contains(s.as_str()),
            "{s} appears in the events: {text}"
        );
    }
}

/// A stranger cannot subscribe to a private app's run events, and is refused as the run view refuses
/// them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stranger_cannot_subscribe_to_a_private_apps_run() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let e = bob
        .pipeline_run_events(&rig.app, &run)
        .await
        .err()
        .expect("refused");
    let seen = bob.pipeline_run(&rig.app, &run).await.unwrap_err();
    assert_eq!(e.code(), seen.code(), "{e} vs {seen}");
    assert!(matches!(e.code(), Some("FORBIDDEN" | "NOT_FOUND")), "{e}");
    let _c = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
}

/// A run's event stream judges its subscriber on every poll, not only when it is opened: a
/// member removed from the app's organization stops seeing the run's steps move and its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_member_stops_receiving_a_runs_events() {
    use futures_util::StreamExt as _;
    let mut rig = Rig::start(&[JOB_A]).await;
    let org = wire(rig.alice.apps().get(&rig.app).await.unwrap())["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let token = wire(
        rig.alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut rig.pk))
            .await
            .unwrap(),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let mut events = Box::pin(bob.pipeline_run_events(&rig.app, &run).await.unwrap());
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .unwrap(),
        Some(PipelineEvent::Snapshot(_))
    ));

    let _r = rig
        .alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut rig.pk))
        .await
        .unwrap();
    let _c = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    let _ended = rig.ended(&run).await;
    let seen = tokio::time::timeout(Duration::from_secs(5), async {
        let mut seen = Vec::new();
        while let Some(e) = events.next().await {
            seen.push(e);
        }
        seen
    })
    .await
    .unwrap_or_default();
    assert!(
        seen.is_empty(),
        "a removed member still received the run's events: {seen:?}"
    );
}

/// One app's run streams on a node are bounded, and a stream that closes gives its slot back. No
/// job node is registered, so the run waits for one and is still going while every stream is open
/// and when it is cancelled: `slow`'s `spin` step ends on its 2 s wall clock once a job node runs
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn subscribers_are_bounded() {
    let rig = Rig::start(&[]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let mut open = Vec::new();
    for _ in 0..calimero_node::api::MAX_RUN_SUBSCRIBERS_PER_APP {
        open.push(rig.alice.pipeline_run_events(&rig.app, &run).await.unwrap());
    }
    let e = rig
        .alice
        .pipeline_run_events(&rig.app, &run)
        .await
        .err()
        .expect("one past the bound is refused");
    assert_eq!(e.code(), Some("TOO_MANY_SUBSCRIBERS"), "{e}");
    drop(open.pop());
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _again = rig.alice.pipeline_run_events(&rig.app, &run).await.unwrap();
    // Cleanup only: `spin` ends at its 2 s wall cap with no retry, so on a loaded runner the
    // run may already have ended (404) by now.
    let _c = rig.alice.cancel_pipeline_run(&rig.app, &run).await;
}

/// A run's event stream ends when its app is deleted and gives its subscriber slot back, instead of
/// polling a view that never answers again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_ends_and_frees_its_slot_when_its_app_is_deleted() {
    use futures_util::StreamExt as _;
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let mut events = Box::pin(rig.alice.pipeline_run_events(&rig.app, &run).await.unwrap());
    assert!(matches!(
        events.next().await,
        Some(PipelineEvent::Snapshot(_))
    ));
    let node = &rig.c.nodes[0].as_ref().unwrap().node;
    assert_eq!(node.pipeline_subscribers.lock().unwrap().len(), 1);
    let _gone = rig.alice.apps().delete(&rig.app).await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while events.next().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "the stream ends");
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the node drops the ended stream's subscriber",
        || node.pipeline_subscribers.lock().unwrap().is_empty(),
    )
    .await;
}
