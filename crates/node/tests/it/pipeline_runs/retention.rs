//! Retention: expired inputs, the files and quota a run holds or releases, the sweep of an
//! idle app, and the result retention its managers set.

use super::*;

/// A start naming a file the app forgot answers `410 INPUT_EXPIRED` and starts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn starting_with_an_expired_input_answers_input_expired() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"will be forgotten").await;
    rig.c
        .advance_all(i64::try_from(BLOB_IDLE_MS).unwrap() + 1000);
    // Any later entry expires what nothing refers to.
    let _other = rig.upload(b"a later file").await;
    let refused = rig
        .alice
        .start_pipeline_run(&rig.app, "fresh", json!({ "docs": [file] }), json!({}))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some("INPUT_EXPIRED"), "{refused}");
}

/// A compute-only app has no tick that collects, but the quota a forgotten file held is still released.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_forgotten_file_releases_its_quota_in_a_compute_only_app() {
    let rig = Rig::start(&[JOB_A]).await;
    let charged = || {
        rig.leader()
            .sys(|s| s.app_file_bytes.get(&rig.app).copied().unwrap_or(0))
    };
    let _forgotten = rig.upload(&[1u8; 4096]).await;
    assert_eq!(charged(), 4096);
    rig.c
        .advance_all(i64::try_from(BLOB_IDLE_MS).unwrap() + 1000);
    // Any later entry expires what nothing refers to.
    let _kept = rig.upload(&[2u8; 100]).await;
    rig.until("the forgotten file's quota is released", async || {
        charged() == 100
    })
    .await;
}

/// What a run still holds, as its retry window does, keeps its quota and bytes through the drain.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_file_a_run_still_holds_keeps_its_quota_when_forgotten_files_are_collected() {
    let rig = Rig::start(&[JOB_A]).await;
    let charged = || {
        rig.leader()
            .sys(|s| s.app_file_bytes.get(&rig.app).copied().unwrap_or(0))
    };
    let held = rig.upload(&vec![7u8; 1024 * 1024]).await;
    let first = rig
        .start_run("strict", json!({ "docs": [held] }), json!({}))
        .await;
    assert_eq!(rig.ended(&first).await["state"], "failed");
    let _forgotten = rig.upload(&[3u8; 50]).await;
    let before = charged();
    rig.c
        .advance_all(i64::try_from(BLOB_IDLE_MS).unwrap() + 1000);
    let _later = rig.upload(&[2u8; 100]).await;
    // The forgotten file's quota is released, so the drain ran; the held file's is not.
    let after = before - 50 + 100;
    rig.until("the forgotten file is collected", async || {
        charged() == after
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(charged(), after);
    let retried = rig
        .alice
        .retry_pipeline_run(
            &rig.app,
            &first,
            json!({ "limits": { "a": { "fuel": 400_000_000u64 } } }),
        )
        .await
        .unwrap();
    let done = rig.ended(retried["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
}

/// An app nothing else writes to still forgets a run's input and intermediate output once the
/// retry window passed, and its file quota comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_idle_compute_only_app_releases_a_runs_files_and_their_quota() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![7u8; 4096]).await;
    let run = rig
        .start_run("fresh", json!({ "docs": [file.clone()] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let counted = || {
        rig.c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.app_file_bytes.get(&rig.app).copied().unwrap_or(0))
    };
    assert!(counted() >= 4096, "the input is charged");
    let step = i64::try_from(SWEEP_EVERY_MS).unwrap() + 1000;
    rig.c
        .advance_all(i64::try_from(INPUT_RETRY_WINDOW_MS).unwrap() + 1000);
    // No write of any kind from here: only the leader's sweep can release anything.
    crate::harness::poll::eventually(WAIT, "the idle app released its files", || async {
        rig.c.advance_all(step);
        let held = counted();
        if held == 0 {
            Ok(())
        } else {
            Err(held)
        }
    })
    .await;
    let refused = rig
        .alice
        .start_pipeline_run(&rig.app, "fresh", json!({ "docs": [file] }), json!({}))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some("INPUT_EXPIRED"), "{refused}");
}

/// An idle app is asked whether a sweep is due once per interval, not on every timer poll.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_idle_app_is_checked_for_a_due_sweep_once_per_interval() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![7u8; 1024]).await;
    let run = rig
        .start_run("fresh", json!({ "docs": [file] }), json!({}))
        .await;
    let _done = rig.ended(&run).await;
    let scans = || -> u64 {
        rig.c
            .nodes
            .iter()
            .flatten()
            .map(|n| n.node.sweep_scans())
            .sum()
    };
    // The first poll after the run may check; every poll after it within the interval must not.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = scans();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(scans(), before, "a poll within the interval asked again");
}

/// Below the cluster version that brings `fileRetention` a run starts without it and the leader
/// logs no sweep, whatever the clock says.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn below_the_file_retention_version_nothing_is_swept() {
    let rig = Rig::start_with(&[JOB_A], |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let file = rig.upload(&vec![7u8; 1024]).await;
    // Nothing refers to it, so a sweep would be due once the clock moves on.
    let _idle = rig.upload(b"nothing refers to this").await;
    let run = rig
        .start_run("fresh", json!({ "docs": [file] }), json!({}))
        .await;
    let _done = rig.ended(&run).await;
    let (retention, final_steps) = rig
        .leader()
        .hosted(&rig.app)
        .unwrap()
        .read_local(|m, _| m.pipeline_head(&run))
        .map(|r| (r.retention, r.final_steps))
        .unwrap();
    assert!(
        (retention.is_none()) && final_steps.is_none(),
        "the run carries no retention"
    );
    rig.c.advance_all(30 * 24 * 60 * 60 * 1000);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let swept = rig
        .leader()
        .hosted(&rig.app)
        .unwrap()
        .read_local(|m, _| m.state.component.head.last_sweep_ms);
    assert_eq!(swept, 0, "a sweep was logged");
}

/// An app's managers set how long its pipeline results are kept: 7 days until set, 1 to 90,
/// by the app's owner or an org manager and nobody else.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_result_retention_is_set_by_the_apps_managers_within_its_range() {
    let mut rig = Rig::start(&[]).await;
    let apps = rig.alice.apps();
    assert_eq!(
        apps.pipeline_settings(&rig.app).await.unwrap().result_days,
        7
    );
    for days in [0, 91] {
        let e = apps
            .pipeline_settings_set(&rig.app, days, Some(&mut rig.pk))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("BAD_RESULT_DAYS"), "{days}: {e}");
    }
    let (bob, mut bob_pk) = signed_up(&rig.c, 1, "bob").await;
    let e = bob
        .apps()
        .pipeline_settings_set(&rig.app, 30, Some(&mut bob_pk))
        .await
        .unwrap_err();
    assert!(matches!(e.code(), Some("FORBIDDEN" | "NOT_FOUND")), "{e}");
    let e = bob.apps().pipeline_settings(&rig.app).await.unwrap_err();
    assert!(matches!(e.code(), Some("FORBIDDEN" | "NOT_FOUND")), "{e}");
    let set = apps
        .pipeline_settings_set(&rig.app, 30, Some(&mut rig.pk))
        .await
        .unwrap();
    assert_eq!(set.result_days, 30);
    assert_eq!(
        apps.pipeline_settings(&rig.app).await.unwrap().result_days,
        30
    );
}

/// Joins the app's organization as `role` and returns the account's client, passkey and id.
async fn joined_as(
    rig: &mut Rig,
    node: usize,
    name: &str,
    role: &str,
) -> (Client, SoftAuthenticator, String, String) {
    let org = wire(rig.alice.apps().get(&rig.app).await.unwrap())["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let (client, pk) = signed_up(&rig.c, node, name).await;
    let token = wire(
        rig.alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": role })), Some(&mut rig.pk))
            .await
            .unwrap(),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = client.orgs().invite_redeem(&token).await.unwrap();
    let id = wire(client.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    (client, pk, org, id)
}

/// An org admin sets the retention; once removed from the organization, or demoted to a member
/// with the same session, the same request is refused and the value stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_manager_who_is_removed_or_demoted_can_no_longer_set_the_result_retention() {
    let mut rig = Rig::start(&[]).await;
    let (bob, mut bob_pk, org, bob_id) = joined_as(&mut rig, 1, "bob", "admin").await;
    let set = bob
        .apps()
        .pipeline_settings_set(&rig.app, 15, Some(&mut bob_pk))
        .await
        .unwrap();
    assert_eq!(set.result_days, 15, "an admin manages the app");
    let _r = rig
        .alice
        .orgs()
        .set_member(&org, &bob_id, typed(json!("member")), Some(&mut rig.pk))
        .await
        .unwrap();
    let e = bob
        .apps()
        .pipeline_settings_set(&rig.app, 20, Some(&mut bob_pk))
        .await
        .unwrap_err();
    assert!(
        matches!(e.code(), Some("FORBIDDEN" | "NOT_FOUND")),
        "demoted: {e}"
    );
    let _r = rig
        .alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut rig.pk))
        .await
        .unwrap();
    let e = bob
        .apps()
        .pipeline_settings_set(&rig.app, 25, Some(&mut bob_pk))
        .await
        .unwrap_err();
    assert!(
        matches!(e.code(), Some("FORBIDDEN" | "NOT_FOUND")),
        "removed: {e}"
    );
    let held = rig.alice.apps().pipeline_settings(&rig.app).await.unwrap();
    assert_eq!(held.result_days, 15, "no refused request changed it");
}

/// The setting needs a passkey session of a manager: an API key of the owner, whatever it is
/// limited to, and a revoked one, are refused and change nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_api_key_cannot_set_the_result_retention() {
    let mut rig = Rig::start(&[]).await;
    let mut keys = Vec::new();
    for body in [
        json!({ "label": "full" }),
        json!({ "label": "read-only", "readOnly": true }),
        json!({ "label": "one-app", "apps": [rig.app.clone()] }),
    ] {
        let made = rig
            .alice
            .auth()
            .apikey_create(typed(body), Some(&mut rig.pk))
            .await
            .unwrap();
        keys.push((made.key_id, made.key));
    }
    for (_id, key) in &keys {
        let machine = rig.c.client(0);
        machine.use_api_key(key).await;
        let e = machine
            .apps()
            .pipeline_settings_set(&rig.app, 30, None)
            .await
            .unwrap_err();
        assert!(e.code().is_some(), "an API key set it: {e}");
    }
    let (id, key) = &keys[0];
    let _r = rig
        .alice
        .auth()
        .apikey_revoke(id, Some(&mut rig.pk))
        .await
        .unwrap();
    let machine = rig.c.client(0);
    machine.use_api_key(key).await;
    assert!(machine.apps().pipeline_settings(&rig.app).await.is_err());
    assert!(machine
        .apps()
        .pipeline_settings_set(&rig.app, 30, None)
        .await
        .is_err());
    let held = rig.alice.apps().pipeline_settings(&rig.app).await.unwrap();
    assert_eq!(held.result_days, 7, "no refused request changed it");
}

/// The setting is a `fileRetention` entry: a cluster with a node below it refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_result_retention_waits_for_the_cluster_version() {
    let mut rig = Rig::start_with(&[], |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let e = rig
        .alice
        .apps()
        .pipeline_settings_set(&rig.app, 30, Some(&mut rig.pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    let held = rig.alice.apps().pipeline_settings(&rig.app).await.unwrap();
    assert_eq!(held.result_days, 7, "the refusal logged nothing");
}
