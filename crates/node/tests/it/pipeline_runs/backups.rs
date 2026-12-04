//! Backups and restores: a run's final outputs are kept, its inputs and intermediates are
//! not.

use super::*;

/// The blob records of `app`'s newest backup in `dir`, by file id, and whether it holds a run scope.
fn backed_up_blobs(
    node: &Node,
    dir: &std::path::Path,
    app: &str,
) -> (std::collections::BTreeMap<String, BlobRecord>, bool) {
    let found = calimero_node::backup::find(dir, node.cluster_key(), app, None).unwrap();
    let (mut blobs, mut scoped) = (std::collections::BTreeMap::new(), false);
    calimero_log::read_snapshot_rows(
        node.cluster_key(),
        found.group,
        &found.snapshot_id,
        &found.path,
        |row| {
            if let calimero_log::PortableRow::Hidden { tag, key, value } = row {
                scoped |= tag == calimero_node::testing::RUN_SCOPE_ROWS;
                if tag == calimero_node::testing::BLOB_ROWS && key.len() == 32 {
                    let record: BlobRecord = calimero_node::stored::read(&value).unwrap();
                    let _prev = blobs.insert(hex::encode(&key), record);
                }
            }
            Ok(())
        },
    )
    .unwrap();
    (blobs, scoped)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_holds_a_runs_final_outputs_and_no_scope_its_inputs_and_intermediates_go_with() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; 4096]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let leader = rig.leader();
    let hosted = leader.hosted(&rig.app).unwrap();
    assert!(
        hosted.read_local(|m, _| m.run_scope(&run)).is_some(),
        "the scope lives on the cluster while the run's files are held"
    );
    let _written = leader.backup().await.unwrap();
    let dir = leader.config.backup_dir.clone().unwrap();
    let (blobs, scoped) = backed_up_blobs(leader, &dir, &rig.app);
    assert!(!scoped, "a run scope is in the backup");

    let scope = |id: &str| blobs[id].file.as_ref().unwrap().scope.clone();
    let finals = output_ids(&done, "b");
    let intermediate: Vec<&String> = blobs
        .iter()
        .filter(|(id, r)| *id != &file && r.file.as_ref().is_some_and(|f| f.held && f.output))
        .map(|(id, _)| id)
        .collect();
    assert!(
        !intermediate.is_empty(),
        "the run made an intermediate file"
    );
    assert_eq!(scope(&file).as_deref(), Some(run.as_str()));
    assert_eq!(scope(intermediate[0]).as_deref(), Some(run.as_str()));
    assert_eq!(scope(&finals[0]), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_final_output_is_still_exported_after_the_runs_scope_is_dropped() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; 4096]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let finals = output_ids(&done, "b");
    let before = rig.alice.export_file(&rig.app, &finals[0]).await.unwrap();
    let step = i64::try_from(SWEEP_EVERY_MS).unwrap() + 1000;
    rig.c
        .advance_all(i64::try_from(INPUT_RETRY_WINDOW_MS).unwrap() + 1000);
    crate::harness::poll::eventually(WAIT, "the run's scope was dropped", || async {
        rig.c.advance_all(step);
        let held = rig
            .leader()
            .hosted(&rig.app)
            .unwrap()
            .read_local(|m, _| m.run_scope(&run));
        if held.is_none() {
            Ok(())
        } else {
            Err(())
        }
    })
    .await;
    let after = rig.alice.export_file(&rig.app, &finals[0]).await.unwrap();
    assert_eq!(before, after, "the final output is the app's own file");
}

/// A file that goes with its run is exported by no route while the run holds it: not the file's
/// record route and not the per-ref one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_scoped_file_is_exported_by_neither_export_route() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; 4096]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let leader = rig.leader();
    let _written = leader.backup().await.unwrap();
    let dir = leader.config.backup_dir.clone().unwrap();
    let (blobs, _) = backed_up_blobs(leader, &dir, &rig.app);
    assert_eq!(
        blobs[&file].file.as_ref().unwrap().scope.as_deref(),
        Some(run.as_str()),
        "the input goes with its run"
    );

    let e = rig.alice.export_file(&rig.app, &file).await.unwrap_err();
    assert_eq!(refused::<()>(Err(e)).0, 404, "the record route");
    let e = rig
        .alice
        .export_ref(&rig.app, &file, &mut Vec::new())
        .await
        .unwrap_err();
    assert_eq!(refused::<()>(Err(e)).0, 404, "the per-ref route");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn after_a_restore_the_final_outputs_open_and_the_inputs_and_intermediates_are_lost() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; 4096]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let finals = output_ids(&done, "b");
    let kept = rig.alice.export_file(&rig.app, &finals[0]).await.unwrap();

    let leader = rig.leader();
    let at = rig.c.app_leader(&rig.app).expect("the app has a leader");
    let _written = leader.backup().await.unwrap();
    let dir = leader.config.backup_dir.clone().unwrap().join(&rig.app);
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap"))
        .collect();
    names.sort();
    let name = names.pop().expect("a backup of the app");
    let ops = rig.c.client(at);
    ops.use_api_key("ops-secret").await;
    let restored = ops
        .transport()
        .approved(
            Request::new(Method::POST, format!("ops/apps/{}/restore", rig.app))
                .json(json!({ "backup": name })),
            None,
            Some(&crate::harness::operator_sign),
        )
        .await
        .unwrap();
    let group = restored["group"].as_u64().unwrap();
    for r in rig.c.nodes.iter().flatten() {
        let node = &r.node;
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            "a node applied the end of the restore",
            || node.sys(|s| s.apps[&rig.app].restore.is_none() && s.apps[&rig.app].group == group),
        )
        .await;
    }

    let after = rig.alice.export_file(&rig.app, &finals[0]).await.unwrap();
    assert_eq!(kept, after, "a final output comes back with the backup");
    assert!(
        rig.alice.export_file(&rig.app, &file).await.is_err(),
        "the input does not leave the app, restored or not"
    );
    let e = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("INPUT_EXPIRED"), "the lost input: {e}");
}
