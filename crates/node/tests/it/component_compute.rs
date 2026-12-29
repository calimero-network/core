//! Starting and cancelling compute runs from app code on a cluster, through the `compute`
//! fixture (`apps/fixture-compute`). No job node is registered, so a run stays queued.

use crate::common;
use crate::harness::poll;
use common::UploadBytes as _;

use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::component::{RunRecord, RunState};
use calimero_node::node::{CallRequest, OrgIndex, JOB_POLL};
use calimero_node::types::Caller;
use calimero_node::Node;
use common::{home_org, mpk_with, signed_up, typed, wire, Cluster, PUBLISHER};
use serde_json::json;
use sha2::Digest;

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

/// The app component of the fixture and the compute components of two releases of it.
struct Releases {
    app: Vec<u8>,
    compute: [Vec<u8>; 2],
}

fn releases() -> Releases {
    let both = common::components("fixture-compute");
    let first = both.compute.clone().expect("a compute component");
    let mut abi = calimero_app_build::abi_of(&first).unwrap().expect("an ABI");
    abi["build"] = json!(2);
    let second = calimero_app_build::with_abi(&first, &abi).unwrap();
    Releases {
        app: both.app,
        compute: [first, second],
    }
}

/// A cluster that takes signed packages, with the first release (`1.0.0`) of the fixture installed.
async fn cluster_with_releases(r: &Releases) -> (Cluster, Client, SoftAuthenticator) {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (owner, pk) = signed_up(&c, 0, "owner").await;
    install(&owner, "1.0.0", &r.app, &r.compute[0]).await;
    (c, owner, pk)
}

async fn install(owner: &Client, version: &str, app: &[u8], compute: &[u8]) {
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let _installed = owner
        .packages()
        .upload(
            mpk_with("com.test.compute", version, app, Some(compute), &key),
            Some(&home_org(owner).await),
        )
        .await
        .unwrap();
}

async fn create(owner: &Client, version: &str) -> String {
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "compute", "package": "com.test.compute", "version": version }),
        ))
        .await
        .map(wire)
        .unwrap();
    created["appId"].as_str().unwrap().to_owned()
}

fn leader_record(c: &Cluster, app: &str, run: &str) -> (RunRecord, Vec<String>) {
    let leader = c.app_leader(app).unwrap();
    let node: &Node = &c.nodes[leader].as_ref().unwrap().node;
    let g = node.hosted(app).unwrap();
    g.read_local(|m, _| (m.run_record(run).unwrap(), m.active_runs()))
}

/// A move hands the joining nodes the app's compute bundle as well as its own: the node it was
/// on may hold the only copy. The app was made while the cluster had one node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_move_brings_the_compute_bundle_along() {
    let r = releases();
    let c = Cluster::start_with(3, |cfg| {
        cfg.allow_unsigned_bundles = false;
        cfg.replicas = 1;
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "owner").await;
    install(&alice, "1.0.0", &r.app, &r.compute[0]).await;
    let app = create(&alice, "1.0.0").await;
    let leader = c.app_leader(&app).unwrap();
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let bundles: Vec<String> = node(leader).sys(|s| {
        let a = &s.apps.records[&app];
        [Some(a.bundle.clone()), a.compute_bundle.clone()]
            .into_iter()
            .flatten()
            .collect()
    });
    assert_eq!(bundles.len(), 2);
    let joins: Vec<usize> = (0..3).filter(|i| *i != leader).collect();
    for i in &joins {
        for b in &bundles {
            // The test drops a node's stored bytes directly, off any runtime path.
            #[allow(clippy::disallowed_methods)]
            node(*i).engine.delete_blob(b).unwrap();
        }
    }
    let ops = c.client(leader);
    ops.use_api_key("ops-secret").await;
    let _moved = ops
        .ops()
        .set_replicas(&app, vec![1, 2, 3], Some(&common::operator_sign))
        .await
        .unwrap();
    for i in &joins {
        for b in &bundles {
            let held = node(*i).engine.get_blob(b).unwrap();
            assert!(held.is_some(), "node {i}, bundle {b}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_starts_a_queued_run_and_an_identical_call_answers_the_same_one() {
    let r = releases();
    let (c, alice, _pk) = cluster_with_releases(&r).await;
    let app = create(&alice, "1.0.0").await;
    // An id the app does not hold is not an input: only the app's own files are.
    let plain = json!({ "id": "ab".repeat(32) });
    let refused = alice
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [plain["id"]] })),
            None,
            None,
            None,
        )
        .await;
    assert!(refused.is_err(), "{refused:?}");
    let up = alice.upload_bytes(&app, vec![7u8; 5000]).await.unwrap();
    let file = up["id"].as_str().unwrap().to_owned();

    let first = alice
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [file] })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let run = first.result.as_str().unwrap().to_owned();
    let again = alice
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [file] })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(again.result, json!(run), "the same job is the same run");

    let (record, active) = leader_record(&c, &app, &run);
    assert_eq!(record.state, RunState::Queued);
    assert_eq!(record.method, "digest");
    assert_eq!(record.inputs.len(), 1);
    assert_eq!(
        (record.inputs[0].id.as_str(), record.inputs[0].size),
        (file.as_str(), 5000)
    );
    assert_eq!(record.result_method, "onDone");
    assert!(!record.owner.is_empty());
    assert_eq!(active, std::slice::from_ref(&run));

    // A follower has applied the same record.
    let follower = (0..3).find(|i| Some(*i) != c.app_leader(&app)).unwrap();
    let node: &Node = &c.nodes[follower].as_ref().unwrap().node;
    let seen = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the follower applied the run",
        || {
            node.hosted(&app)
                .and_then(|g| g.read_local(|m, _| m.run_record(&run)))
        },
    )
    .await;
    assert_eq!(seen, record, "the follower's record");

    // Other inputs are another run, and a file that is not the app's is refused.
    let other = alice
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [] })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_ne!(other.result, json!(run));
    let missing = alice
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": ["00".repeat(32)] })),
            None,
            None,
            None,
        )
        .await;
    assert!(missing.is_err(), "{missing:?}");

    // A cancel is recorded on the active run; nothing grants it, so the leader may end it cancelled.
    let _ok = alice
        .apps()
        .call(
            &app,
            "cancel",
            Some(json!({ "run": run })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let (record, _) = leader_record(&c, &app, &run);
    assert!(record.cancel_requested);
    assert!(
        matches!(record.state, RunState::Queued | RunState::Cancelled),
        "{:?}",
        record.state
    );
    let unknown = alice
        .apps()
        .call(
            &app,
            "cancel",
            Some(json!({ "run": "nobody" })),
            None,
            None,
            None,
        )
        .await;
    assert!(unknown.is_err(), "{unknown:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_on_an_app_without_a_compute_component_is_refused_and_records_nothing() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(common::component("fixture-compute"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "compute", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let up = alice.upload_bytes(&app, vec![7u8; 5000]).await.unwrap();

    let refused = alice
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [up["id"]] })),
            None,
            None,
            None,
        )
        .await;
    let error = format!("{refused:?}");
    assert!(error.contains("no compute component"), "{error}");

    let leader = c.app_leader(&app).unwrap();
    let node: &Node = &c.nodes[leader].as_ref().unwrap().node;
    let active = node
        .hosted(&app)
        .unwrap()
        .read_local(|m, _| m.active_runs());
    assert!(active.is_empty(), "{active:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_keeps_the_compute_component_it_started_on_through_an_upgrade() {
    let r = releases();
    let (c, owner, mut pk) = cluster_with_releases(&r).await;
    install(&owner, "1.0.1", &r.app, &r.compute[1]).await;
    let app = create(&owner, "1.0.0").await;

    let before = owner
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [] })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let up = owner
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.0.1" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let file = owner.upload_bytes(&app, vec![7u8; 5000]).await.unwrap();
    let after = owner
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [file["id"]] })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    let first = sha256_hex(&r.compute[0]);
    let second = sha256_hex(&r.compute[1]);
    let compute_of = |run: &serde_json::Value| {
        leader_record(&c, &app, run.as_str().unwrap())
            .0
            .compute_bundle
    };
    assert_eq!(compute_of(&before.result), Some(first));
    assert_eq!(compute_of(&after.result), Some(second));
}

/// `component` with its result method `onDone` renamed `onDone2` in its ABI.
fn renamed_result(component: &[u8]) -> Vec<u8> {
    let mut abi = calimero_app_build::abi_of(component)
        .unwrap()
        .expect("an ABI");
    let methods = abi["methods"].as_object_mut().unwrap();
    // The compute component's ABI lists only the compute methods.
    if let Some(on_done) = methods.remove("onDone") {
        let _prev = methods.insert("onDone2".into(), on_done);
    }
    for method in abi["methods"].as_object_mut().unwrap().values_mut() {
        if method["compute"]["result"] == "onDone" {
            method["compute"]["result"] = json!("onDone2");
        }
    }
    calimero_app_build::with_abi(component, &abi).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upgrade_that_drops_the_result_method_of_an_active_run_is_refused() {
    let r = releases();
    let (_c, owner, mut pk) = cluster_with_releases(&r).await;
    install(
        &owner,
        "1.0.1",
        &renamed_result(&r.app),
        &renamed_result(&r.compute[0]),
    )
    .await;
    let idle = create(&owner, "1.0.0").await;
    let up = owner
        .apps()
        .upgrade(&idle, typed(json!({ "version": "1.0.1" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "no run needs it: {up}");

    let app = create(&owner, "1.0.0").await;
    let _run = owner
        .apps()
        .call(
            &app,
            "startDigest",
            Some(json!({ "inputs": [] })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let e = owner
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.0.1" })), Some(&mut pk))
        .await
        .unwrap_err();
    assert!(
        format!("{:?}", e.details()).contains("RunNeedsResultMethod"),
        "{e}"
    );
}

/// The result method of a run may read its organization's roles and teams: on a leader behind it
/// the run stays open, and ends once the leader caught up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runs_result_method_waits_for_the_organization() {
    let r = releases();
    let (c, owner, _pk) = cluster_with_releases(&r).await;
    let org = home_org(&owner).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let mut placed = None;
    for _ in 0..12 {
        let app = create(&owner, "1.0.0").await;
        let leader = c.app_leader(&app).unwrap();
        if !node(leader).leads_org(&org) && !node(leader).system.status().is_leader {
            placed = Some((app, leader));
            break;
        }
    }
    let (app, leader) = placed.expect("an app led by a follower of its organization");
    let leader = node(leader);
    let call = |method: &'static str, args: serde_json::Value| {
        (owner.apps()).call(&app, method, Some(args), None, None, None)
    };
    let run = call("startDigest", json!({ "inputs": [] })).await.unwrap();
    let run = run.result.as_str().unwrap().to_owned();
    let _ok = call("cancel", json!({ "run": run })).await;

    let ended = |run: &str| !leader_record(&c, &app, run).1.contains(&run.to_owned());
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "nothing held back, it ends",
        || ended(&run),
    )
    .await;

    let run = call("startDigest", json!({ "inputs": [] })).await.unwrap();
    let run = run.result.as_str().unwrap().to_owned();
    let group = leader.sys(|s| s.tenant_groups[&org]);
    let dir = leader.config.data_dir.clone();
    let index = leader.tenant_status(&org).unwrap().applied;
    calimero_log::testing::hold_apply(&dir, group);
    let _ok = (owner.orgs()).metadata(&org, json!({ "after": 1 })).await;
    let account = leader.sys(|s| s.apps.records[&app].owner.clone());
    // As a gate that judged the caller just before the change hands it over.
    let cancel = CallRequest {
        sys_index: Some(0),
        org_index: Some(OrgIndex { group, index }),
        ..CallRequest::new(
            app.clone(),
            "cancel".into(),
            json!({ "run": run }),
            Caller::Account { account },
        )
    };
    let out = leader.call_component(&cancel).await.unwrap();
    assert!(out.error.is_null(), "{:?}", out.error);
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    let early = ended(&run);
    calimero_log::testing::release_apply(&dir, group);
    assert!(!early, "ended on a leader behind");
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "it ends once the leader caught up",
        || ended(&run),
    )
    .await;
    assert_eq!(leader_record(&c, &app, &run).0.state, RunState::Cancelled);
}

/// A leader that has not applied the install of a run's compute component leaves the run queued,
/// and places it once it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_whose_component_its_leader_cannot_look_up_yet_waits() {
    let r = releases();
    let (c, owner, mut pk) = cluster_with_releases(&r).await;
    let app = create(&owner, "1.0.0").await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let behind = (1..3)
        .find(|i| !node(*i).system.status().is_leader)
        .unwrap();
    let lead = |to: usize| {
        let (c, app) = (&c, &app);
        let node = &node;
        async move {
            poll::eventually(poll::EVENTUALLY, "it leads the app", || async {
                match c.app_leader(app) {
                    Some(i) if i == to => return Ok(()),
                    Some(i) => {
                        let g = node(i).hosted(app).unwrap();
                        g.hand_lead_to(to as u64 + 1)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    None => {}
                }
                Err("not yet".to_owned())
            })
            .await;
        }
    };
    lead(0).await;
    common::another_leads_org(&c.nodes, behind, &home_org(&owner).await).await;
    let dir = &node(behind).config.data_dir;
    let root = calimero_node::node::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(dir, root);
    install(&owner, "1.0.1", &r.app, &r.compute[1]).await;
    let to = typed(json!({ "version": "1.0.1" }));
    let up = owner.apps().upgrade(&app, to, Some(&mut pk)).await;
    assert_eq!(up.map(wire).unwrap()["status"], "ok");
    let inputs = Some(json!({ "inputs": [] }));
    let run = (owner
        .apps()
        .call(&app, "startDigest", inputs, None, None, None))
    .await
    .unwrap();
    let run = run.result.as_str().unwrap().to_owned();
    lead(behind).await;
    // Past the leader's first pass and the wait of its round.
    tokio::time::sleep(JOB_POLL + node(behind).config.read_wait * 2).await;
    let (waiting, _) = leader_record(&c, &app, &run);
    calimero_log::testing::release_apply(dir, root);
    assert_eq!(waiting.state, RunState::Queued);
    let job = c.start_job_node(4, |_| {}).await;
    c.register_job_node(4, &job.url).await;
    poll::until(poll::EVENTUALLY, "the run is placed", || {
        let (record, _) = leader_record(&c, &app, &run);
        assert_ne!(record.state, RunState::Failed, "{:?}", record.final_);
        !record.attempts.is_empty()
    })
    .await;
}
