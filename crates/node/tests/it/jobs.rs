//! Jobs through a cluster: the budget a call states over HTTP reaches the call's entry and the job
//! app code submits, every bad budget is refused before anything runs, and a job's ticks and steps
//! run on job nodes until the runner finishes.

#![allow(
    clippy::result_large_err,
    reason = "the helper passes on calimero_client::Error as the client returns it"
)]

use std::time::Duration;

use calimero_client::receipt::{
    verify_job_runs, verify_signed_job_receipt, JobExpect, ReceiptAnswer,
};
use calimero_client::types::{TeamJoin, ViewsRequestConsistency};
use calimero_client::visitor::Visitor;
use calimero_client::{Client, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::component::jobs::{job_file_id, Job, JobState};
use calimero_node::component::RunState;
use calimero_node::node::ComputeLimits;
use calimero_node::Node;
use serde_json::{json, Value};

use crate::common;
use crate::component_cluster::{join_org, new_org};
use common::UploadBytes as _;
use common::{
    code, home_org, mpk_parts, mpk_with, sha256_hex, signed_up, stream, typed, wire, Cluster,
    PUBLISHER,
};

async fn cluster_with_app() -> (Cluster, Client, String) {
    let (c, owner, _pk, app) = cluster_with_owned_app().await;
    (c, owner, app)
}

/// [`cluster_with_app`], and the owner's passkey.
async fn cluster_with_owned_app() -> (Cluster, Client, SoftAuthenticator, String) {
    let both = common::components("fixture-compute");
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (owner, pk) = signed_up(&c, 0, "owner").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let compute = both.compute.expect("a compute component");
    let _installed = owner
        .packages()
        .upload(
            mpk_with("com.test.compute", "1.0.0", &both.app, Some(&compute), &key),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap();
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "compute", "package": "com.test.compute", "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    (c, owner, pk, app)
}

const WAIT: Duration = Duration::from_secs(180);

async fn intent(owner: &Client, app: &str, body: Value) -> calimero_client::Result<Value> {
    owner
        .transport()
        .json(
            Request::new(
                reqwest::Method::POST,
                format!("apps/{app}/intents").as_str(),
            )
            .json(body),
        )
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_budget_a_call_states_over_http_is_the_budget_of_the_job_it_submits() {
    let (c, owner, app) = cluster_with_app().await;
    let mut ids = Vec::new();
    for plain in [&b"steps: []"[..], b"input"] {
        let up = owner.upload_bytes(&app, plain.to_vec()).await.unwrap();
        ids.push(up["id"].as_str().unwrap().to_owned());
    }
    let (yaml, input) = (&ids[0], &ids[1]);
    let stated = json!({ "fuel": "1000", "wallMs": "60000" });
    let args = json!({ "runner": "digest", "yaml": yaml, "inputs": [input], "fuel": "10" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let answer = intent(&owner, &app, body).await.unwrap();
    let job = answer["result"].as_str().unwrap().to_owned();
    assert!(job.starts_with('j'), "{answer}");

    let leader = c.app_leader(&app).unwrap();
    let node: &Node = &c.nodes[leader].as_ref().unwrap().node;
    let record = node
        .hosted(&app)
        .unwrap()
        .read_local(|m, _| m.job(&job).unwrap());
    assert_eq!(
        (record.budget.max.fuel, record.budget.max.wall_ms),
        (10, 60_000)
    );
    assert_eq!(record.yaml.id, job_file_id(&job, yaml));
    assert_eq!(record.inputs[0].id, job_file_id(&job, input));
    let state = owner
        .apps()
        .view(
            &app,
            "jobState",
            Some(json!({ "job": job })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(state.result, "running");

    let unstated = json!({ "method": "submitJob", "args": args });
    let answer = intent(&owner, &app, unstated).await.unwrap();
    assert_eq!(answer["result"], "refused:MAX_USAGE_REQUIRED", "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_bad_budget_is_refused_at_the_route_before_anything_runs() {
    let (_c, owner, app) = cluster_with_app().await;
    for bad in [
        json!({ "fuel": "0", "wallMs": "1" }),
        json!({ "fuel": "-1", "wallMs": "1" }),
        json!({ "fuel": "1.5", "wallMs": "1" }),
        json!({ "fuel": 5, "wallMs": "1" }),
        json!({ "fuel": "99999999999999999999999", "wallMs": "1" }),
        json!({ "fuel": "1" }),
    ] {
        let body = json!({ "method": "submitJob", "args": {}, "maxUsage": bad });
        let e = intent(&owner, &app, body).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_MAX_USAGE"), "{bad}: {e}");
    }
    // A view reached through `/methods` judges the budget too, though it starts nothing.
    let view = owner
        .transport()
        .json(
            Request::new(
                reqwest::Method::POST,
                format!("apps/{app}/methods/outcome").as_str(),
            )
            .json(json!({ "args": { "run": "r" }, "maxUsage": { "fuel": "0", "wallMs": "1" } })),
        )
        .await
        .unwrap_err();
    assert_eq!(view.code(), Some("BAD_MAX_USAGE"), "{view}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_ticks_run_on_job_nodes_carrying_the_runners_state_until_it_finishes() {
    let (c, owner, app) = cluster_with_app().await;
    for n in c.nodes.iter().flatten() {
        n.node.set_compute_limits(ComputeLimits {
            poll: Duration::from_millis(200),
            ..ComputeLimits::default()
        });
    }
    let job_node = c.start_job_node(4, |_| {}).await;
    c.register_job_node(4, &job_node.url).await;
    c.wait_job_slots(4).await;
    let yaml = owner
        .upload_bytes(&app, b"steps: []".to_vec())
        .await
        .unwrap();
    let yaml = yaml["id"].as_str().unwrap().to_owned();
    let stated = json!({ "fuel": "100000000000", "wallMs": "600000" });
    let args = json!({ "runner": "runner", "yaml": yaml, "inputs": [] });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let answer = intent(&owner, &app, body).await.unwrap();
    let job = answer["result"].as_str().unwrap().to_owned();

    let leader = c.app_leader(&app).unwrap();
    let node: &Node = &c.nodes[leader].as_ref().unwrap().node;
    let read = || {
        node.hosted(&app)
            .unwrap()
            .read_local(|m, _| m.job(&job).unwrap())
    };
    crate::harness::poll::until(WAIT, "the job ended", || read().state != JobState::Running).await;
    let record = read();
    assert_eq!(
        (record.state, record.reason.as_deref()),
        (JobState::Finished, None)
    );
    assert_eq!((record.ticks, record.runs), (2, 2));
    let tick0 = node
        .hosted(&app)
        .unwrap()
        .read_local(|m, _| m.run_record(&format!("{job}:t0")));
    let kept = &tick0.unwrap().final_.unwrap().outputs[0];
    let delivered = delivered_to(&owner, node, &app, &job).await;
    assert_eq!(
        delivered["files"],
        json!([kept.id]),
        "tick 0's state, read by tick 1"
    );
    assert_eq!(delivered["name"], "state.txt");
    let said = owner
        .apps()
        .view(
            &app,
            "jobEnd",
            Some(json!({ "job": job })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    let end: Value = serde_json::from_str(said.result.as_str().expect("no end recorded")).unwrap();
    assert_eq!(
        end,
        json!({ "state": "finished", "reason": null, "delivered": 1, "dropped": 0, "droppedCodes": [] }),
        "the job's final delivery reached the app"
    );
    assert!(record.state_file.is_none(), "tick 1 kept no state");
    assert_eq!(record.budget.held.fuel, 0);
    assert!(record.budget.used.fuel > 0);
    let status = owner
        .apps()
        .view(
            &app,
            "jobState",
            Some(json!({ "job": job })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(status.result, "finished");
    let t0 = format!("{job}:t0");
    let listed = owner.apps().runs(&app, None, None).await.unwrap();
    assert!(
        listed.items.iter().all(|r| r.run != t0),
        "a job's run is listed"
    );
    let e = owner.apps().run(&app, &t0).await.unwrap_err();
    assert_eq!(
        e.code(),
        Some("NOT_FOUND"),
        "a job is seen only through jobs.status"
    );
    drop(job_node);
}

/// A registered job node with a fast poll on every cluster node; dropping it stops it.
async fn with_job_node(c: &Cluster) -> impl Sized {
    for n in c.nodes.iter().flatten() {
        n.node.set_compute_limits(ComputeLimits {
            poll: Duration::from_millis(200),
            ..ComputeLimits::default()
        });
    }
    let job_node = c.start_job_node(4, |_| {}).await;
    c.register_job_node(4, &job_node.url).await;
    c.wait_job_slots(4).await;
    job_node
}

/// Submits a job of `runner` over `yaml` through `app` and waits for it to end: its id, and the
/// app's leader node.
async fn ended_job<'c>(
    c: &'c Cluster,
    owner: &Client,
    app: &str,
    runner: &str,
    yaml: &[u8],
) -> (String, &'c Node) {
    let yaml = owner.upload_bytes(app, yaml.to_vec()).await.unwrap();
    let args = json!({ "runner": runner, "yaml": yaml["id"], "inputs": [] });
    let stated = json!({ "fuel": "100000000000", "wallMs": "900000" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let answer = intent(owner, app, body).await.unwrap();
    let job = answer["result"].as_str().unwrap().to_owned();
    let node: &Node = &c.nodes[c.app_leader(app).unwrap()].as_ref().unwrap().node;
    let read = || job_of(node, app, &job);
    crate::harness::poll::until(WAIT, "the job ended", || read().state != JobState::Running).await;
    (job, node)
}

/// What `app`'s `onDelivered` recorded for job `job`'s one delivery, once it reached the app and
/// no row of it is left pending.
async fn delivered_to(owner: &Client, node: &Node, app: &str, job: &str) -> Value {
    let reached = || {
        let pending = node
            .hosted(app)
            .unwrap()
            .read_local(|m, _| m.job_deliveries(job));
        job_of(node, app, job).delivered == 1 && pending.is_empty()
    };
    crate::harness::poll::until(WAIT, "the file reached the app", reached).await;
    let said = owner
        .apps()
        .view(
            app,
            "delivery",
            Some(json!({ "job": job, "index": 0 })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    serde_json::from_str(said.result.as_str().expect("no delivery recorded")).unwrap()
}

/// The SHA-256 and uploader of `app`'s own file `id`, as its record on `node` holds them.
fn own_file(node: &Node, app: &str, id: &Value) -> (String, Option<String>) {
    let raw: [u8; 32] = hex::decode(id.as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let record = node
        .hosted(app)
        .unwrap()
        .read_local(|m, _| m.state.component.blobs.records.get(&raw).cloned())
        .expect("the app holds no such file");
    (hex::encode(&record.file.sha256.0), record.file.uploader)
}

/// Another instance of the compute package.
async fn second_app(owner: &Client) -> String {
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "other", "package": "com.test.compute", "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    created["appId"].as_str().unwrap().to_owned()
}

fn job_of(node: &Node, app: &str, job: &str) -> Job {
    node.hosted(app)
        .unwrap()
        .read_local(|m, _| m.job(job).unwrap())
}

/// A job's deliveries that are cut on the async worker run again in full and arrive once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_delivery_reaches_the_app_once() {
    let (c, owner, app) = cluster_with_app().await;
    let _job_node = with_job_node(&c).await;
    let nodes = || c.nodes.iter().flatten().map(|n| &n.node);
    for n in nodes() {
        n.set_attempt_limits(calimero_node::node::AttemptLimits {
            host_calls: Duration::ZERO,
            ..Default::default()
        });
    }
    let cut = || nodes().map(|n| n.attempts()[1]).sum::<u64>();
    let before = cut();
    let (job, node) = ended_job(&c, &owner, &app, "chain", b"two steps").await;
    let delivered = delivered_to(&owner, node, &app, &job).await;
    assert_eq!(delivered["name"], "out.txt");
    assert_eq!(job_of(node, &app, &job).delivered, 1);
    // The submit, and the delivery.
    assert!(cut() >= before + 2, "{} cut", cut() - before);
}

fn run_of(node: &Node, app: &str, run: &str) -> calimero_node::component::RunRecord {
    node.hosted(app)
        .unwrap()
        .read_local(|m, _| m.run_record(run))
        .unwrap_or_else(|| panic!("no run {run}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_second_step_reads_what_its_first_made_on_a_job_node() {
    let (c, owner, app) = cluster_with_app().await;
    let _job_node = with_job_node(&c).await;
    let yaml = b"two steps";
    let (job, node) = ended_job(&c, &owner, &app, "chain", yaml).await;
    let record = job_of(node, &app, &job);
    assert_eq!(
        (record.state, record.reason.as_deref()),
        (JobState::Finished, None)
    );
    assert_eq!((record.ticks, record.runs), (3, 5));
    let b = run_of(node, &app, &format!("{job}:s1.0"));
    assert_eq!(b.inputs.len(), 1, "step b reads one file, step a's");
    let gone = node
        .hosted(&app)
        .unwrap()
        .read_local(|m, _| m.run_record(&format!("{job}:s0.0")));
    assert!(gone.is_none(), "tick 0's runs go once tick 2 starts");
    let delivered = delivered_to(&owner, node, &app, &job).await;
    let submitter = record.principal.account().unwrap();
    assert_eq!(
        (
            &delivered["name"],
            &delivered["submitter"],
            &delivered["via"]
        ),
        (&json!("out.txt"), &json!(submitter), &Value::Null)
    );
    let want = [&yaml[..], b"!!"].concat();
    assert_eq!(
        own_file(node, &app, &delivered["files"][0]),
        (sha256_hex(&want), Some(format!("job:{job}"))),
        "each step appended once, and the app holds its own copy"
    );
    assert_eq!(record.budget.held.fuel, 0);
    let other = second_app(&owner).await;
    let none = owner
        .apps()
        .view(
            &other,
            "delivery",
            Some(json!({ "job": job, "index": 0 })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(none.result, Value::Null, "another app got the delivery");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_step_runs_the_package_release_it_pinned_on_a_job_node() {
    let (c, owner, app) = cluster_with_app().await;
    let redact = common::components("compute-redact").compute.unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let _installed = owner
        .packages()
        .upload(
            mpk_parts(
                "com.test.redact",
                "1.0.0",
                None,
                Some(&redact),
                "0.1.0",
                &key,
            ),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap();
    let _job_node = with_job_node(&c).await;
    let csv = b"name,secret\nann,s1\n";
    let (job, node) = ended_job(&c, &owner, &app, "redacting", csv).await;
    let record = job_of(node, &app, &job);
    assert_eq!(
        (record.state, record.reason.as_deref()),
        (JobState::Finished, None)
    );
    let step = run_of(node, &app, &format!("{job}:s0.0"));
    assert_eq!(step.method, "redact");
    assert_eq!(
        step.compute_bundle,
        Some(sha256_hex(&redact)),
        "the pinned release's bundle"
    );
    assert_ne!(
        step.compute_bundle, record.compute_bundle,
        "not the app's own component"
    );
    let pins = node
        .hosted(&app)
        .unwrap()
        .read_local(|m, _| m.job_pins(&job));
    assert_eq!(pins.len(), 1);
    assert_eq!(
        (pins[0].package.as_str(), pins[0].version.as_str()),
        ("com.test.redact", "1.0.0")
    );
    let delivered = delivered_to(&owner, node, &app, &job).await;
    assert_eq!(delivered["name"], "redacted.csv");
    assert_eq!(
        own_file(node, &app, &delivered["files"][0]).0,
        sha256_hex(b"name,secret\nann,\n"),
        "the secret cells are dropped"
    );
}

/// The `(term, seq)` the id of job `job` was drawn at.
fn drawn_at(job: &str) -> (u64, u64) {
    let mut parts = job
        .trim_start_matches('j')
        .split('-')
        .map(|n| n.parse().unwrap());
    (parts.next().unwrap(), parts.next().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_jobs_finals_draw_no_id_app_code_could_count() {
    let (c, owner, app) = cluster_with_app().await;
    for n in c.nodes.iter().flatten() {
        n.node.set_compute_limits(ComputeLimits {
            poll: Duration::from_millis(200),
            ..ComputeLimits::default()
        });
    }
    let job_node = c.start_job_node(4, |_| {}).await;
    c.register_job_node(4, &job_node.url).await;
    c.wait_job_slots(4).await;
    let yaml = owner
        .upload_bytes(&app, b"steps: []".to_vec())
        .await
        .unwrap();
    let args = json!({ "runner": "runner", "yaml": yaml["id"], "inputs": [] });
    let stated = json!({ "fuel": "100000000000", "wallMs": "600000" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let first = intent(&owner, &app, body.clone()).await.unwrap()["result"]
        .as_str()
        .unwrap()
        .to_owned();
    let leader = c.app_leader(&app).unwrap();
    let node: &Node = &c.nodes[leader].as_ref().unwrap().node;
    let ended = || {
        node.hosted(&app)
            .unwrap()
            .read_local(|m, _| m.job(&first).unwrap().state != JobState::Running)
    };
    crate::harness::poll::until(WAIT, "the job ended", ended).await;
    let pending = || {
        node.hosted(&app)
            .unwrap()
            .read_local(|m, _| m.job_deliveries(&first).is_empty())
    };
    crate::harness::poll::until(WAIT, "its deliveries ended", pending).await;
    // A delivery runs the app's own method, so it draws an id as any call does: each file's and
    // the job's final one.
    let delivered = u64::from(job_of(node, &app, &first).delivered) + 1;
    let second = intent(&owner, &app, body).await.unwrap()["result"]
        .as_str()
        .unwrap()
        .to_owned();
    let (term, seq) = drawn_at(&first);
    assert_eq!(
        drawn_at(&second),
        (term, seq + 1 + delivered),
        "the first job's two tick finals drew ids app code sees"
    );
    drop(job_node);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deliveries_pending_across_an_upgrade_that_renames_the_method_reach_the_new_one() {
    let (c, owner, mut pk, app) = cluster_with_owned_app().await;
    let _job_node = with_job_node(&c).await;
    let nodes = || c.nodes.iter().flatten().map(|n| &n.node);
    // The leader's round reads the release, then waits here with each delivery pending.
    for n in nodes() {
        n.hold_deliveries(true);
    }
    let (first, _) = ended_job(&c, &owner, &app, "chain", b"one").await;
    let (second, node) = ended_job(&c, &owner, &app, "chain", b"two").await;
    for job in [&first, &second] {
        let pending = node
            .hosted(&app)
            .unwrap()
            .read_local(|m, _| m.job_deliveries(job));
        assert_eq!(pending.len(), 1, "{job}'s delivery waits");
    }
    let v2 = common::components("fixture-compute-v2");
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let _installed = owner
        .packages()
        .upload(
            mpk_with("com.test.compute", "2.0.0", &v2.app, None, &key),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap();
    let up = owner
        .apps()
        .upgrade(&app, typed(json!({ "version": "2.0.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    for n in nodes() {
        n.hold_deliveries(false);
    }
    for job in [&first, &second] {
        let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
        let ended = || {
            let pending = node
                .hosted(&app)
                .unwrap()
                .read_local(|m, _| m.job_deliveries(job));
            pending.is_empty()
        };
        crate::harness::poll::until(WAIT, "the delivery ended", ended).await;
        assert_eq!(
            job_of(node, &app, job).delivered,
            1,
            "{job} was dead-lettered"
        );
        let said = owner
            .apps()
            .view(
                &app,
                "delivery",
                Some(json!({ "job": job, "index": 0 })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap();
        let said: Value = serde_json::from_str(said.result.as_str().unwrap()).unwrap();
        assert_eq!(said["method"], "onFiles", "{said}");
    }
}

/// `POST /apps/{app}/jobs/{job}/cancel` as `client` sends it.
async fn cancel_route(client: &Client, app: &str, job: &str) -> calimero_client::Result<Value> {
    let path = format!("apps/{app}/jobs/{job}/cancel");
    (client.transport())
        .json(Request::new(reqwest::Method::POST, path.as_str()))
        .await
}

/// What `jobState` reads for `job`.
async fn job_state(client: &Client, app: &str, job: &str) -> String {
    let consistency = Some(ViewsRequestConsistency::Strong);
    let args = Some(json!({ "job": job }));
    let said = client.apps().view(app, "jobState", args, consistency, None);
    said.await.unwrap().result.as_str().unwrap().to_owned()
}

/// A compute app in an organization of `owner`'s, granted to a team where `member` is a member
/// and `reader` is read-only, with one running job the owner submitted.
struct OrgJob {
    c: Cluster,
    owner: Client,
    pk: SoftAuthenticator,
    member: Client,
    reader: Client,
    app: String,
    job: String,
}

async fn org_job() -> OrgJob {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (owner, mut pk) = signed_up(&c, 0, "owner").await;
    let (member, _m) = signed_up(&c, 1, "member").await;
    let (reader, _r) = signed_up(&c, 2, "reader").await;
    let org = new_org(&owner, "Jobs").await;
    let team = owner
        .orgs()
        .team_create(&org, "Team", TeamJoin::Everyone, None)
        .await
        .unwrap()
        .team_id;
    for (who, role) in [(&member, "member"), (&reader, "readOnly")] {
        join_org(&owner, &mut pk, who, &org, "member").await;
        let id = who.auth().me().await.map(wire).unwrap()["accountId"].clone();
        let body = typed(json!({ "account": id, "role": role }));
        let _ok = (owner.orgs())
            .team_set_member(&org, &team, body, Some(&mut pk))
            .await
            .unwrap();
    }
    let both = common::components("fixture-compute");
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let mpk = mpk_with(
        "com.test.compute",
        "1.0.0",
        &both.app,
        both.compute.as_deref(),
        &key,
    );
    let _installed = owner.packages().upload(mpk, Some(&org)).await.unwrap();
    let grants = json!([{ "kind": "team", "team": team }]);
    let body = json!({ "name": "compute", "package": "com.test.compute", "version": "1.0.0", "org": org, "grants": grants });
    let app = owner.apps().create(typed(body)).await.unwrap().app_id;

    let yaml = owner
        .upload_bytes(&app, b"steps: []".to_vec())
        .await
        .unwrap();
    let args = json!({ "runner": "digest", "yaml": yaml["id"], "inputs": [] });
    let stated = json!({ "fuel": "1000", "wallMs": "60000" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let job = intent(&owner, &app, body).await.unwrap()["result"]
        .as_str()
        .unwrap()
        .to_owned();
    OrgJob {
        c,
        owner,
        pk,
        member,
        reader,
        app,
        job,
    }
}

/// Only the app's owner, in a passkey session, cancels a job through the route: a member, a
/// read-only member, the owner's own API key, a visitor and a caller with no account change nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_apps_owner_cancels_a_job_through_the_route() {
    let OrgJob {
        c,
        owner,
        mut pk,
        member,
        reader,
        app,
        job,
    } = org_job().await;
    let made = owner
        .auth()
        .apikey_create(typed(json!({ "label": "all" })), Some(&mut pk))
        .await
        .unwrap();
    let keyed = c.client(0);
    keyed.use_api_key(&made.key).await;
    let link = owner
        .apps()
        .public_link_create(&app, None, None, None, None, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    let visitor = c.client(0);
    let token = link["token"].as_str().unwrap();
    visitor.use_visitor(Visitor::new(token, [3; 32])).await;
    let nobody = c.client(0);
    for (who, client) in [
        ("a member", &member),
        ("a read-only member", &reader),
        ("the owner's API key", &keyed),
        ("a visitor", &visitor),
        ("no account", &nobody),
    ] {
        let e = cancel_route(client, &app, &job).await.unwrap_err();
        assert!(matches!(code(&e).0, 401 | 403 | 404), "{who}: {e}");
        assert_eq!(job_state(&owner, &app, &job).await, "running", "{who}");
    }

    let cancelled = cancel_route(&owner, &app, &job).await.unwrap();
    assert_eq!(cancelled, json!({ "job": job }));
    assert_eq!(job_state(&owner, &app, &job).await, "cancelled");
    let again = cancel_route(&owner, &app, &job).await.unwrap_err();
    assert_eq!(code(&again), (409, "JOB_ENDED".to_owned()), "{again}");
    let unknown = cancel_route(&owner, &app, "j0-1-0").await.unwrap_err();
    assert_eq!(code(&unknown), (404, "NO_SUCH_JOB".to_owned()), "{unknown}");
    // An id of any length is no job's.
    let long = "j".repeat(4_000);
    let unknown = cancel_route(&owner, &app, &long).await.unwrap_err();
    assert_eq!(code(&unknown), (404, "NO_SUCH_JOB".to_owned()), "{unknown}");
    assert_eq!(job_state(&owner, &app, &job).await, "cancelled");
}

/// Ownership is read at the cancel: once the owner hands the app to a member, the former owner is
/// refused, and the new owner finds the job already cancelled by the hand-over.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_former_owner_cannot_cancel_a_job_once_the_app_is_handed_on() {
    let OrgJob {
        c,
        owner,
        mut pk,
        member,
        app,
        job,
        ..
    } = org_job().await;
    let to = member.auth().me().await.map(wire).unwrap()["accountId"].clone();
    owner
        .apps()
        .transfer(&app, to.as_str().unwrap(), None, Some(&mut pk))
        .await
        .unwrap();
    let e = cancel_route(&owner, &app, &job).await.unwrap_err();
    assert_eq!(code(&e).0, 403, "{e}");
    crate::harness::poll::until(WAIT, "the hand-over cancelled the job", || {
        let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
        job_of(node, &app, &job).state == JobState::Cancelled
    })
    .await;
    let again = cancel_route(&member, &app, &job).await.unwrap_err();
    assert_eq!(code(&again), (409, "JOB_ENDED".to_owned()), "{again}");
}

/// The submitter cancels its job with a call while a step runs on a job node: that run ends
/// cancelled, the job ends `cancelled`, and `jobState` reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_submitters_cancel_stops_its_jobs_step_running_on_a_job_node() {
    let (c, owner, app) = cluster_with_app().await;
    let _job_node = with_job_node(&c).await;
    let yaml = owner.upload_bytes(&app, b"endless".to_vec()).await.unwrap();
    let args = json!({ "runner": "endless", "yaml": yaml["id"], "inputs": [] });
    let stated = json!({ "fuel": "1000000000000", "wallMs": "900000" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let job = intent(&owner, &app, body).await.unwrap()["result"]
        .as_str()
        .unwrap()
        .to_owned();
    let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
    let step = format!("{job}:s0.0");
    let running = || {
        node.hosted(&app)
            .unwrap()
            .read_local(|m, _| m.run_record(&step))
            .is_some_and(|r| r.state == RunState::Running && !r.attempts.is_empty())
    };
    crate::harness::poll::until(WAIT, "the step runs on the job node", running).await;

    let body = json!({ "method": "cancelJob", "args": { "job": job } });
    assert_eq!(intent(&owner, &app, body).await.unwrap()["result"], "ok");
    let stopped = || run_of(node, &app, &step).state == RunState::Cancelled;
    crate::harness::poll::until(WAIT, "the step's run ended cancelled", stopped).await;
    assert_eq!(job_of(node, &app, &job).state, JobState::Cancelled);
    assert_eq!(job_state(&owner, &app, &job).await, "cancelled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_submit_charges_its_jobs_copies_though_the_app_holds_the_files() {
    let (c, owner, app) = cluster_with_app().await;
    let counted = || {
        c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.apps.app_file_bytes.get(&app).copied().unwrap_or(0))
    };
    let yaml = owner
        .upload_bytes(&app, b"steps: []".to_vec())
        .await
        .unwrap();
    let input = owner.upload_bytes(&app, vec![7; 1_000]).await.unwrap();
    let files = 9 + 1_000;
    crate::harness::poll::until(Duration::from_secs(10), "the uploads are charged", || {
        counted() == files
    })
    .await;
    let args = json!({ "runner": "runner", "yaml": yaml["id"], "inputs": [input["id"]] });
    let stated = json!({ "fuel": "100000000000", "wallMs": "600000" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let answer = intent(&owner, &app, body).await.unwrap();
    assert!(
        answer["result"].as_str().unwrap().starts_with('j'),
        "{answer}"
    );
    crate::harness::poll::until(
        Duration::from_secs(10),
        "the job's copies are charged",
        || counted() == 2 * files,
    )
    .await;
}

/// An app handed on ends its running job `APP_TRANSFERRED`, and no run of it is assigned under
/// the new owner: its receipt still verifies against the owner it was submitted under.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_transfer_cancels_its_running_job_before_any_run_is_assigned_under_the_new_owner() {
    let OrgJob {
        c,
        owner,
        mut pk,
        member,
        app,
        job,
        ..
    } = org_job().await;
    let to = member.auth().me().await.map(wire).unwrap()["accountId"].clone();
    owner
        .apps()
        .transfer(&app, to.as_str().unwrap(), None, Some(&mut pk))
        .await
        .unwrap();
    let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
    crate::harness::poll::until(WAIT, "the job ended", || {
        job_of(node, &app, &job).state != JobState::Running
    })
    .await;
    let record = job_of(node, &app, &job);
    assert_eq!(
        (record.state, record.reason.as_deref()),
        (JobState::Cancelled, Some("APP_TRANSFERRED"))
    );
    let _job_node = with_job_node(&c).await;
    let tick = format!("{job}:t0");
    assert!(
        run_of(node, &app, &tick).attempt(1).is_none(),
        "no run is assigned under the new owner"
    );
    let answer = receipt_as(&member, &app, &job, Some(2)).await.unwrap();
    let receipt = verify_signed_job_receipt(
        &answer,
        &receipt_key(&c, answer.node).await,
        &JobExpect {
            app: &app,
            job: &job,
            min_version: 2,
        },
    )
    .unwrap();
    assert_eq!(receipt.state, "cancelled");
    verify_job_runs(&receipt).unwrap();
}

/// A hand-over command that arrives after the app moved on again must not end the job of the
/// app's current owner: the leader reads the owner itself, so a command naming `member` ends
/// nothing while the app still belongs to the job's owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_late_hand_over_command_does_not_end_the_current_owners_job() {
    let OrgJob {
        c,
        member,
        app,
        job,
        ..
    } = org_job().await;
    let to = member.auth().me().await.map(wire).unwrap()["accountId"].clone();
    let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
    assert_eq!(job_of(node, &app, &job).state, JobState::Running);
    let req = calimero_node::node::CallRequest::host(
        app.clone(),
        "__jobs_transferred",
        json!({ "owner": to }),
        calimero_node::types::Caller::System,
    );
    let _applied = node.call(&req).await.unwrap();
    assert_eq!(
        job_of(node, &app, &job).state,
        JobState::Running,
        "the app still belongs to the job's owner"
    );
}

/// The hand-over command is lost (the app changes hands in the system state alone): the job's
/// next attempt is named under the new owner, apply refuses it and ends the job, and the receipt
/// still verifies against the owner it was submitted under.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_hand_over_command_leaves_the_apply_guard_to_end_the_job_at_its_next_attempt() {
    let OrgJob {
        c,
        owner,
        mut pk,
        member,
        app,
        job,
        ..
    } = org_job().await;
    for n in c.nodes.iter().flatten() {
        n.node.lose_hand_over_commands(true);
    }
    let to = member.auth().me().await.map(wire).unwrap()["accountId"].clone();
    owner
        .apps()
        .transfer(&app, to.as_str().unwrap(), None, Some(&mut pk))
        .await
        .unwrap();
    let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
    assert_eq!(
        job_of(node, &app, &job).state,
        JobState::Running,
        "no command was sent"
    );
    let _job_node = with_job_node(&c).await;
    crate::harness::poll::until(WAIT, "the next attempt ended the job", || {
        job_of(node, &app, &job).state != JobState::Running
    })
    .await;
    let record = job_of(node, &app, &job);
    assert_eq!(
        (record.state, record.reason.as_deref()),
        (JobState::Cancelled, Some("APP_TRANSFERRED"))
    );
    let deadline = std::time::Instant::now() + WAIT;
    let answer = loop {
        match receipt_as(&member, &app, &job, Some(2)).await {
            Ok(answer) => break answer,
            Err(e) if std::time::Instant::now() < deadline => {
                assert_eq!(e.1, "JOB_NOT_ENDED");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => panic!("no receipt: {e:?}"),
        }
    };
    let receipt = verify_signed_job_receipt(
        &answer,
        &receipt_key(&c, answer.node).await,
        &JobExpect {
            app: &app,
            job: &job,
            min_version: 2,
        },
    )
    .unwrap();
    verify_job_runs(&receipt).unwrap();
}

/// A receipt names the owner the job was submitted under, so it still verifies once the app is
/// handed on and its new owner reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_still_verifies_once_the_app_is_handed_on() {
    let OrgJob {
        c,
        owner,
        mut pk,
        member,
        app,
        job,
        ..
    } = org_job().await;
    let _job_node = with_job_node(&c).await;
    let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
    crate::harness::poll::until(WAIT, "the job ended", || {
        job_of(node, &app, &job).state != JobState::Running
    })
    .await;
    let to = member.auth().me().await.map(wire).unwrap()["accountId"].clone();
    let to = to.as_str().unwrap().to_owned();
    owner
        .apps()
        .transfer(&app, &to, None, Some(&mut pk))
        .await
        .unwrap();
    let answer = receipt_as(&member, &app, &job, Some(2)).await.unwrap();
    let receipt = verify_signed_job_receipt(
        &answer,
        &receipt_key(&c, answer.node).await,
        &JobExpect {
            app: &app,
            job: &job,
            min_version: 2,
        },
    )
    .unwrap();
    assert_ne!(receipt.owner, to, "the receipt names the submit-time owner");
    verify_job_runs(&receipt).unwrap();
}

/// Whom a job receipt is read by: its status and code, or the receipt.
async fn receipt_as(
    who: &Client,
    app: &str,
    job: &str,
    version: Option<u64>,
) -> Result<ReceiptAnswer, (u16, String)> {
    who.apps()
        .job_receipt_receipt(app, job, version)
        .await
        .map(|r| serde_json::from_value(wire(r)).unwrap())
        .map_err(|e| match &e {
            calimero_client::Error::Api { status, .. } => {
                (*status, e.code().unwrap_or_default().to_owned())
            }
            other => panic!("not an API refusal: {other}"),
        })
}

/// The receipt key of node `id`, as the operator reads it.
async fn receipt_key(c: &Cluster, id: u64) -> [u8; 32] {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let key = ops
        .ops()
        .receipt_key(&id.to_string())
        .await
        .map(wire)
        .unwrap();
    hex::decode(key["key"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap()
}

fn refused(code: &str, status: u16) -> Result<ReceiptAnswer, (u16, String)> {
    Err((status, code.to_owned()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_reads_the_signed_receipt_of_an_ended_job_and_it_verifies_offline() {
    let (c, owner, app) = cluster_with_app().await;
    let _job_node = with_job_node(&c).await;
    let (job, node) = ended_job(&c, &owner, &app, "chain", b"two steps").await;
    let delivered = delivered_to(&owner, node, &app, &job).await;
    let record = job_of(node, &app, &job);

    let v1 = receipt_as(&owner, &app, &job, None).await.unwrap();
    let default_is_one = receipt_as(&owner, &app, &job, Some(1)).await.unwrap();
    assert_eq!(default_is_one.receipt["version"], 1);
    let key = receipt_key(&c, v1.node).await;
    let r1 = verify_signed_job_receipt(
        &v1,
        &key,
        &JobExpect {
            app: &app,
            job: &job,
            min_version: 1,
        },
    )
    .unwrap();
    assert_eq!(
        (r1.version, r1.job.as_str(), r1.app.as_str()),
        (1, job.as_str(), app.as_str())
    );
    assert_eq!(
        (r1.state.as_str(), r1.runner.as_str()),
        ("finished", "chain")
    );
    assert_eq!(r1.release, record.release);
    assert_eq!(r1.deliveries.len(), 1);
    assert_eq!(r1.deliveries[0].name, "out.txt");
    assert_eq!(
        r1.deliveries[0].file.id,
        delivered["files"][0].as_str().unwrap()
    );
    assert!(
        r1.runs.iter().any(|r| r.run == format!("{job}:t0")),
        "tick runs: {:?}",
        r1.runs
    );
    assert_eq!(r1.runs.len(), usize::try_from(record.runs).unwrap());
    assert!(r1.runs.iter().all(|r| r.job.is_none()) && r1.job_attestations.is_empty());

    let v2 = receipt_as(&owner, &app, &job, Some(2)).await.unwrap();
    let r2 = verify_signed_job_receipt(
        &v2,
        &receipt_key(&c, v2.node).await,
        &JobExpect {
            app: &app,
            job: &job,
            min_version: 1,
        },
    )
    .unwrap();
    assert_eq!((r2.version, r2.job.as_str()), (2, job.as_str()));
    assert_eq!(r2.deliveries, r1.deliveries);
    assert!(
        r2.runs.iter().all(|r| r.job.is_some()),
        "evidence on every run"
    );
    assert!(!r2.job_attestations.is_empty());
    let keys = verify_job_runs(&r2).unwrap();
    assert_eq!(keys.len(), r2.job_attestations.len());

    let mut changed = v2.clone();
    changed.receipt["runner"] = json!("chaim");
    assert!(
        verify_signed_job_receipt(
            &changed,
            &key,
            &JobExpect {
                app: &app,
                job: &job,
                min_version: 1
            }
        )
        .is_err(),
        "a changed receipt"
    );
    let mut resigned = v2.clone();
    let flipped = if resigned.signature.starts_with('0') {
        "1"
    } else {
        "0"
    };
    resigned.signature.replace_range(..1, flipped);
    assert!(
        verify_signed_job_receipt(
            &resigned,
            &key,
            &JobExpect {
                app: &app,
                job: &job,
                min_version: 1
            }
        )
        .is_err(),
        "a changed signature"
    );
    assert!(
        verify_signed_job_receipt(
            &v2,
            &[7; 32],
            &JobExpect {
                app: &app,
                job: &job,
                min_version: 1
            }
        )
        .is_err(),
        "another key"
    );
}

/// The submitter's `jobs.release` of an ended job, from a logged call: the job is marked released
/// and its receipt still answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_submitter_releases_an_ended_job_and_its_receipt_still_answers() {
    let (c, owner, app) = cluster_with_app().await;
    let _job_node = with_job_node(&c).await;
    let (job, node) = ended_job(&c, &owner, &app, "chain", b"two steps").await;
    let _delivered = delivered_to(&owner, node, &app, &job).await;
    let release = |job: &str| json!({ "method": "releaseJob", "args": { "job": job } });
    assert!(!job_of(node, &app, &job).released);
    assert_eq!(
        intent(&owner, &app, release(&job)).await.unwrap()["result"],
        "ok"
    );
    assert!(job_of(node, &app, &job).released);
    assert_eq!(
        intent(&owner, &app, release(&job)).await.unwrap()["result"],
        "ok"
    );
    assert!(receipt_as(&owner, &app, &job, None).await.is_ok());
    assert_eq!(job_state(&owner, &app, &job).await, "finished");
    let gone = intent(&owner, &app, release("j0-1-0")).await.unwrap();
    assert_eq!(gone["result"], "ok", "a job that is not there answers ok");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_receipt_is_refused_without_a_reason_to_read_it() {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _cp) = signed_up(&c, 1, "carol").await;
    let (dave, _d) = signed_up(&c, 1, "dave").await;
    let id = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = id(
        alice
            .orgs()
            .create("Jobs", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    for member in [&bob, &carol] {
        let token = id(
            alice
                .orgs()
                .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = member.orgs().invite_redeem(&token).await.unwrap();
    }
    let carol_id = id(carol.auth().me().await.map(wire).unwrap(), "accountId");
    let team = id(
        alice
            .orgs()
            .team_create(
                &org,
                "Team",
                calimero_client::types::TeamJoin::Everyone,
                None,
            )
            .await
            .map(wire)
            .unwrap(),
        "teamId",
    );
    let _ok = alice
        .orgs()
        .team_set_member(
            &org,
            &team,
            typed(json!({ "account": carol_id, "role": "readOnly" })),
            Some(&mut a),
        )
        .await
        .unwrap();
    let both = common::components("fixture-compute");
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let compute = both.compute.expect("a compute component");
    let _installed = alice
        .packages()
        .upload(
            mpk_with("com.test.compute", "1.0.0", &both.app, Some(&compute), &key),
            Some(&org),
        )
        .await
        .unwrap();
    let created = alice
        .apps()
        .create(typed(
            json!({ "name": "compute", "package": "com.test.compute", "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = id(created, "appId");
    let _job_node = with_job_node(&c).await;
    let (job, _node) = ended_job(&c, &alice, &app, "chain", b"two steps").await;
    assert!(receipt_as(&alice, &app, &job, None).await.is_ok());

    let (api_key, secret) = alice
        .auth()
        .apikey_create(typed(json!({ "apps": [app] })), Some(&mut a))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let _ = api_key;
    let agent = c.client(2);
    agent.use_api_key(&secret).await;

    let made = alice
        .apps()
        .public_link_create(&app, Some("Link"), None, Some(5), None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let visitor = Visitor::new(made["token"].as_str().unwrap(), [1; 32]);
    let as_visitor = c.client(2);
    as_visitor.use_visitor(visitor).await;

    assert_eq!(
        receipt_as(&bob, &app, &job, None).await,
        refused("FORBIDDEN", 403),
        "member"
    );
    assert_eq!(
        receipt_as(&carol, &app, &job, None).await,
        refused("FORBIDDEN", 403),
        "read-only"
    );
    assert_eq!(
        receipt_as(&dave, &app, &job, None).await,
        refused("NOT_FOUND", 404),
        "outsider"
    );
    assert_eq!(
        receipt_as(&agent, &app, &job, None).await,
        refused("FORBIDDEN", 403),
        "API key"
    );
    assert_eq!(
        receipt_as(&as_visitor, &app, &job, None).await,
        refused("VISITOR_ONLY", 403),
        "visitor"
    );
    assert_eq!(
        receipt_as(&c.client(2), &app, &job, None).await,
        refused("UNAUTHENTICATED", 401),
        "public"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_is_refused_for_a_running_or_unknown_job_or_an_unknown_version() {
    let (c, owner, app) = cluster_with_app().await;
    // No job node is registered, so the job stays running.
    let yaml = owner
        .upload_bytes(&app, b"steps: []".to_vec())
        .await
        .unwrap();
    let args = json!({ "runner": "runner", "yaml": yaml["id"], "inputs": [] });
    let stated = json!({ "fuel": "100000000000", "wallMs": "900000" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let job = intent(&owner, &app, body).await.unwrap()["result"]
        .as_str()
        .unwrap()
        .to_owned();
    for version in [None, Some(2)] {
        assert_eq!(
            receipt_as(&owner, &app, &job, version).await,
            refused("JOB_NOT_ENDED", 409)
        );
    }
    assert_eq!(
        receipt_as(&owner, &app, "j9-9", None).await,
        refused("NO_SUCH_JOB", 404)
    );
    for version in [0, 3] {
        assert_eq!(
            receipt_as(&owner, &app, &job, Some(version)).await,
            refused("BAD_VERSION", 400)
        );
    }
    drop(c);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_app_reads_its_jobs_signed_receipt_in_a_view_and_never_in_a_call() {
    let (c, owner, app) = cluster_with_app().await;
    let _job_node = with_job_node(&c).await;
    let (job, node) = ended_job(&c, &owner, &app, "chain", b"two steps").await;
    let _delivered = delivered_to(&owner, node, &app, &job).await;
    for (evidence, version) in [(false, 1), (true, 2)] {
        let said = owner
            .apps()
            .view(
                &app,
                "jobReceipt",
                Some(json!({ "job": job, "evidence": evidence })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap();
        let answer: ReceiptAnswer = serde_json::from_str(said.result.as_str().unwrap()).unwrap();
        let receipt = verify_signed_job_receipt(
            &answer,
            &receipt_key(&c, answer.node).await,
            &JobExpect {
                app: &app,
                job: &job,
                min_version: 1,
            },
        )
        .unwrap();
        assert_eq!(
            (receipt.version, receipt.job.as_str()),
            (version, job.as_str())
        );
        let over_http = receipt_as(&owner, &app, &job, Some(u64::from(version)))
            .await
            .unwrap();
        assert_eq!(
            over_http.receipt, answer.receipt,
            "the view and the route agree"
        );
    }
    let unknown = owner
        .apps()
        .view(
            &app,
            "jobReceipt",
            Some(json!({ "job": "j9-9", "evidence": false })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(unknown.result, "refused:NO_SUCH_JOB");
    let logged = owner
        .apps()
        .call(
            &app,
            "jobReceiptInCall",
            Some(json!({ "job": job })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(logged.result, "refused:RECEIPT_VIEW_ONLY");
    let direct = owner
        .apps()
        .view(
            &app,
            "__job_receipt",
            Some(json!({ "job": job, "evidence": false })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(direct.code(), Some("RESERVED_METHOD"), "{direct}");
}

/// A job reads, on a job node, a file joined of two uploaded parts, the first a whole 16 MiB segment:
/// every byte arrives, and the receipt and the run's assignment name the joined file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_reads_a_file_joined_of_uploaded_parts_whole_and_its_receipt_names_it() {
    const MIB: usize = 1024 * 1024;
    let (c, owner, app) = cluster_with_app().await;
    let _job_node = with_job_node(&c).await;
    let (first, second) = (stream(16 * MIB, 1), stream(5 * MIB + 123, 2));
    let mut parts = Vec::new();
    for bytes in [&first, &second] {
        let up = owner.upload_bytes(&app, bytes.clone()).await.unwrap();
        parts.push(up["id"].as_str().unwrap().to_owned());
    }
    let joined = intent(
        &owner,
        &app,
        json!({ "method": "joinFiles", "args": { "ids": parts } }),
    )
    .await
    .unwrap();
    let joined = joined["result"].as_str().unwrap().to_owned();
    let yaml = owner
        .upload_bytes(&app, joined.clone().into_bytes())
        .await
        .unwrap();
    let args = json!({ "runner": "through", "yaml": yaml["id"], "inputs": [joined] });
    let stated = json!({ "fuel": "100000000000", "wallMs": "900000" });
    let body = json!({ "method": "submitJob", "args": args, "maxUsage": stated });
    let answer = intent(&owner, &app, body).await.unwrap();
    let job = answer["result"].as_str().unwrap().to_owned();
    let node: &Node = &c.nodes[c.app_leader(&app).unwrap()].as_ref().unwrap().node;
    let read = || job_of(node, &app, &job);
    crate::harness::poll::until(WAIT, "the job ended", || read().state != JobState::Running).await;
    let record = read();
    let step = format!(
        "{:?}",
        node.hosted(&app)
            .unwrap()
            .read_local(|m, _| m.run_record(&format!("{job}:s0.0")))
    );
    assert_eq!(
        (record.state, record.reason.as_deref()),
        (JobState::Finished, None),
        "{step}"
    );

    let delivered = delivered_to(&owner, node, &app, &job).await;
    let want = [&first[..], &second[..], b"!"].concat();
    assert_eq!(
        own_file(node, &app, &delivered["files"][0]).0,
        sha256_hex(&want),
        "the job read every byte of both parts, in order"
    );

    let total = (first.len() + second.len()) as u64;
    let v2 = receipt_as(&owner, &app, &job, Some(2)).await.unwrap();
    let r2 = verify_signed_job_receipt(
        &v2,
        &receipt_key(&c, v2.node).await,
        &JobExpect {
            app: &app,
            job: &job,
            min_version: 1,
        },
    )
    .unwrap();
    assert_eq!(
        (r2.inputs[0].id.as_str(), r2.inputs[0].size),
        (&*joined, total)
    );
    let step = r2.runs.iter().find(|r| r.step == "a").unwrap();
    let assigned = step
        .job
        .as_ref()
        .and_then(|j| j.assignment.as_ref())
        .unwrap();
    assert_eq!(
        (assigned.inputs[0].id.as_str(), assigned.inputs[0].size),
        (&*joined, total),
        "the assignment names the joined file"
    );
    assert_eq!(
        step.outputs[0].size,
        total + 1,
        "the step made the joined file and one byte"
    );
    verify_job_runs(&r2).unwrap();
}
