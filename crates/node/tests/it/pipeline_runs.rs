//! Pipeline runs driven by an app's leader through real job nodes: each step's work is an
//! ordinary compute run, placed, retried and ended by the run driver, and the pipeline loop only
//! decides which step starts when. The package is the `compute` fixture's compute component
//! alone (a compute-only app).

use crate::common;
use crate::component_cluster::mpk_using;
use common::UploadBytes as _;
use futures_util::StreamExt as _;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use calimero_client::pipeline_events::PipelineEvent;
use calimero_client::{Client, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::component::blobs::{BlobRecord, BLOB_IDLE_MS};
use calimero_node::component::{
    FailedReason, FinalOutcome, RunRecord, FINISHED_PIPELINE_RUNS_KEPT, INPUT_RETRY_WINDOW_MS,
    MAX_ACTIVE_PIPELINE_RUNS, SWEEP_EVERY_MS,
};
use calimero_node::node::ComputeLimits;
use calimero_node::Node;
use common::{mpk_with_pipelines, signed_up, typed, wire, Cluster, JobNode, PUBLISHER};
use reqwest::Method;
use serde_json::{json, Value};

const JOB_A: u64 = 4;
const JOB_B: u64 = 5;
const WAIT: Duration = Duration::from_secs(180);
const QUEUED_TIMEOUT: Duration = Duration::from_secs(3); // far below the 10 minutes a node waits
const INPUT_LEN: usize = 3 * 1024 * 1024 + 512 * 1024; // 3.5 MiB
const AMPLE_COST: u64 = 1_000_000_000; // a cap no test run reaches

const CHAIN: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: chain
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs] }
  b: { method: digest, inputs: [a.outputs] }
  c: { method: echo, args: { value: b.result } }
outputs: [b.outputs, c.outputs]
";

const BROKEN: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: broken
inputs:
  docs: { kind: files, maxItems: 2 }
params:
  rounds: { type: number, default: 1, min: 1, max: 3 }
steps:
  a: { method: burn }
  b: { method: digest, inputs: [inputs.docs], needs: [a] }
  c: { method: echo, needs: [b] }
";

const SLOW: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: slow
steps:
  a: { method: spin }
  b: { method: digest, needs: [a] }
";

const LOTS: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: lots
inputs:
  docs: { kind: files }
steps:
  each: { method: check, forEach: inputs.docs, maxItems: 200, maxParallel: 6, allowFailures: 5% }
  all: { method: digest, collect: each.outputs }
outputs: [each.outputs, all.outputs]
";

const BATCHED: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: batched
inputs:
  docs: { kind: files }
steps:
  each: { method: check, forEach: inputs.docs, maxItems: 20, batch: 4 }
";

const EMPTY: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: empty
steps:
  none: { method: echo, args: { value: [] } }
  each: { method: check, forEach: none.outputs, maxItems: 5 }
";

const SMALL: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: small
inputs:
  docs: { kind: files }
steps:
  each: { method: check, forEach: inputs.docs, maxItems: 2 }
outputs: [each.outputs]
";

const EAGER: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: eager
failFast: true
steps:
  bad: { method: burn }
  slow: { method: spin }
  later: { method: digest, needs: [slow] }
";

const RESUME: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: resume
inputs:
  docs: { kind: files }
steps:
  each: { method: check, forEach: inputs.docs, maxItems: 20, maxParallel: 3 }
  all: { method: digest, collect: each.outputs }
";

const PARTIAL: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: partial
inputs:
  docs: { kind: files }
params:
  p: { type: string, default: one }
steps:
  a: { method: digest, inputs: [inputs.docs] }
  b: { method: echo, needs: [a], args: { value: [params.p] } }
  c: { method: echo, inputs: [a.outputs], args: { value: b.result } }
outputs: [a.outputs]
";

const SALTED: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: salted
params:
  salt: { type: string, secret: true }
  tag: { type: string, default: plain }
steps:
  a: { method: echo, args: { value: [params.salt, params.tag] } }
outputs: [a.outputs]
";

const FRESH: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: fresh
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs], cache: false }
";

const COSTED: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: costed
inputs:
  docs: { kind: files }
steps:
  each: { method: check, forEach: inputs.docs, maxItems: 20 }
";

const RAISE: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: raise
inputs:
  docs: { kind: files }
steps:
  each: { method: digest, forEach: inputs.docs, maxItems: 20, allowFailures: 2, limits: { fuel: 50000000 } }
outputs: [each.outputs]
";

const STRICT: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: strict
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs], limits: { fuel: 50000000 } }
";

const METERED: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: metered
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs] }
";

const PLACED: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: placed
inputs:
  docs: { kind: files }
steps:
  named: { method: digest, inputs: [inputs.docs], pool: big }
  plain: { method: digest, inputs: [inputs.docs] }
";

const CHAIN_V2: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: chain
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs] }
  b: { method: digest, inputs: [a.outputs] }
  c: { method: echo, args: { value: b.result } }
  d: { method: echo, needs: [c] }
";

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// The production limits, but a leader that polls its job nodes every 200 ms.
fn test_limits() -> ComputeLimits {
    ComputeLimits {
        poll: Duration::from_millis(200),
        ..ComputeLimits::default()
    }
}

struct Rig {
    c: Cluster,
    alice: Client,
    pk: SoftAuthenticator,
    app: String,
    compute: Vec<u8>,
    jobs: Vec<JobNode>,
    priced: AtomicBool,
}

impl Rig {
    async fn start(job_ids: &[u64]) -> Self {
        Self::start_with(job_ids, |_| {}).await
    }

    async fn start_with(job_ids: &[u64], configure: impl Fn(&mut calimero_node::Config)) -> Self {
        Self::start_full(job_ids, false, configure).await
    }

    /// [`Rig::start_with`]; `with_app_code` also ships the fixture app, whose methods publish a
    /// run's output and grant a download.
    async fn start_full(
        job_ids: &[u64],
        with_app_code: bool,
        configure: impl Fn(&mut calimero_node::Config),
    ) -> Self {
        let c = Cluster::start_with(3, |cfg| {
            cfg.allow_unsigned_bundles = false;
            configure(cfg);
        })
        .await;
        // A step's end is seen within 200 ms here, not the 2 s a cluster polls at.
        for n in c.nodes.iter().flatten() {
            n.node.set_compute_limits(test_limits());
        }
        let (alice, pk) = signed_up(&c, 0, "alice").await;
        let _org = alice.orgs().create("alice org", None, None).await.unwrap();
        let both = common::components("fixture-compute");
        let compute = both.compute.expect("a compute component");
        let wasm = with_app_code.then_some(both.app);
        let pipelines = [
            ("pipelines/chain.yaml", CHAIN),
            ("pipelines/broken.yaml", BROKEN),
            ("pipelines/slow.yaml", SLOW),
            ("pipelines/lots.yaml", LOTS),
            ("pipelines/batched.yaml", BATCHED),
            ("pipelines/empty.yaml", EMPTY),
            ("pipelines/small.yaml", SMALL),
            ("pipelines/eager.yaml", EAGER),
            ("pipelines/resume.yaml", RESUME),
            ("pipelines/partial.yaml", PARTIAL),
            ("pipelines/fresh.yaml", FRESH),
            ("pipelines/costed.yaml", COSTED),
            ("pipelines/raise.yaml", RAISE),
            ("pipelines/strict.yaml", STRICT),
            ("pipelines/metered.yaml", METERED),
            ("pipelines/placed.yaml", PLACED),
        ];
        let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
        let _installed = alice
            .packages()
            .upload(
                mpk_with_pipelines(
                    "com.test.job",
                    "1.0.0",
                    wasm.as_deref(),
                    Some(&compute),
                    &pipelines,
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
        let mut jobs = Vec::new();
        for id in job_ids {
            let job = c.start_job_node(*id, |_| {}).await;
            c.register_job_node(*id, &job.url).await;
            jobs.push(job);
        }
        Self {
            c,
            alice,
            pk,
            app,
            compute,
            jobs,
            priced: AtomicBool::new(false),
        }
    }

    /// The app's leader, or during an election any live node hosting it: callers poll or route.
    fn leader(&self) -> &Node {
        let hosting = |i: &usize| {
            self.c.nodes[*i]
                .as_ref()
                .is_some_and(|r| r.node.hosted(&self.app).is_some())
        };
        let i = self
            .c
            .app_leader(&self.app)
            .or_else(|| (0..self.c.nodes.len()).find(hosting))
            .expect("a live node hosts the app");
        &self.c.nodes[i].as_ref().unwrap().node
    }

    async fn upload(&self, plain: &[u8]) -> String {
        for _ in 0..5 {
            match self.alice.upload_bytes(&self.app, plain.to_vec()).await {
                Ok(up) => return up["id"].as_str().unwrap().to_owned(),
                Err(e) if e.code() == Some("FILES_UNAVAILABLE") => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => panic!("upload failed: {e}"),
            }
        }
        panic!("upload kept failing");
    }

    /// Sent raw so the status is checked: generated clients read only the documented `200`.
    async fn start_run(&self, pipeline: &str, inputs: Value, params: Value) -> String {
        let req = Request::new(
            Method::POST,
            format!("apps/{}/pipelines/{pipeline}/runs", self.app),
        )
        .json(json!({ "inputs": inputs, "params": params }));
        let resp = self.alice.transport().send(req).await.unwrap();
        assert_eq!(
            resp.status().as_u16(),
            200,
            "start answers the documented status"
        );
        let started: Value = resp.json().await.unwrap();
        started["run"].as_str().unwrap().to_owned()
    }

    async fn run(&self, run: &str) -> Value {
        self.alice.pipeline_run(&self.app, run).await.unwrap()
    }

    /// The pipeline run once it is no longer running.
    async fn ended(&self, run: &str) -> Value {
        crate::harness::poll::eventually(WAIT, &format!("pipeline run {run} ended"), || async {
            let v = self.run(run).await;
            if v["state"] == "running" {
                Err(v)
            } else {
                Ok(v)
            }
        })
        .await
    }

    async fn until(&self, what: &str, mut ready: impl AsyncFnMut() -> bool) {
        let started = Instant::now();
        while !ready().await {
            assert!(started.elapsed() < WAIT, "{what}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn record(&self, run: &str) -> RunRecord {
        self.leader()
            .hosted(&self.app)
            .unwrap()
            .read_local(|m, _| m.run_record(run))
            .unwrap()
    }

    /// Every compute run record the app's leader keeps.
    fn all_records(&self) -> Vec<RunRecord> {
        self.leader()
            .hosted(&self.app)
            .unwrap()
            .read_local(|m, _| m.runs_page(100, None).0)
    }
}

const CALLER: &str = "com.test.caller";

#[allow(clippy::result_large_err, reason = "the client's own error type")]
impl Rig {
    /// An instance of an app whose release `uses` the pipeline package as `jobs`
    /// (`apps/fixture-kv`), not yet linked to anything.
    async fn calling_app(&self, name: &str) -> String {
        let uses = json!({ "package": "com.test.job", "range": "^1", "mode": "attach" });
        let made = self.app_using(CALLER, uses, name).await;
        made["appId"].as_str().unwrap().to_owned()
    }

    /// Publishes `package`, an app that `uses` `jobs`, and creates an instance of it.
    async fn app_using(&self, package: &str, jobs: Value, name: &str) -> Value {
        set_prices(self).await; // an app's start is capped
        let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
        let wasm = common::component("fixture-kv");
        let mpk = mpk_using(package, "1.0.0", &wasm, &key, &[], json!({ "jobs": jobs }));
        let _installed = self.alice.packages().upload(mpk, None).await.unwrap();
        let body = json!({ "name": name, "package": package, "version": "1.0.0" });
        let made = self.alice.apps().create(typed(body)).await;
        common::wire(made.unwrap())
    }

    /// Alice attaches the pipeline app to `caller`'s `jobs` reference, with her passkey.
    async fn link(&mut self, caller: &str) {
        let body = typed(json!({ "app": self.app }));
        let _row = self
            .alice
            .apps()
            .link(caller, "jobs", body, Some(&mut self.pk))
            .await
            .unwrap();
    }

    /// `caller`'s `pipelineStart` of the rig's pipeline app, run by alice: the run's id.
    async fn app_start(
        &self,
        caller: &str,
        pipeline: &str,
        inputs: Value,
        key: Option<&str>,
    ) -> Result<String, calimero_client::Error> {
        let args = json!({
            "app": self.app, "pipeline": pipeline, "inputs": inputs, "key": key,
            "maxCost": AMPLE_COST.to_string()
        });
        let answer = self
            .alice
            .apps()
            .call(caller, "pipelineStart", Some(args), None, None)
            .await?;
        Ok(answer.result.as_str().unwrap().to_owned())
    }

    /// `caller`'s `pipelineGet` of `run`: the view it was shown.
    async fn app_get(&self, caller: &str, run: &str) -> Result<Value, calimero_client::Error> {
        let args = json!({ "app": self.app, "run": run });
        let answer = self
            .alice
            .apps()
            .view(caller, "pipelineGet", Some(args), None, None)
            .await?;
        Ok(serde_json::from_str(answer.result.as_str().unwrap()).unwrap())
    }

    async fn app_cancel(&self, caller: &str, run: &str) -> Result<(), calimero_client::Error> {
        let args = json!({ "app": self.app, "run": run });
        let _done = self
            .alice
            .apps()
            .call(caller, "pipelineCancel", Some(args), None, None)
            .await?;
        Ok(())
    }
}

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

/// The `error` and `message` of the refusal an app's cross-app call passed on.
fn refusal(e: calimero_client::Error) -> (String, String) {
    let fields = &e.details().unwrap_or_else(|| panic!("{e}"))["fields"];
    let of = |k: &str| fields[k].as_str().unwrap_or_default().to_owned();
    (of("error"), of("message"))
}

impl Rig {
    /// Every pipeline run the pipeline app keeps.
    async fn runs(&self) -> Vec<Value> {
        let listed = self.alice.pipeline_runs(&self.app).await.unwrap();
        listed["runs"].as_array().unwrap().clone()
    }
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

#[allow(clippy::result_large_err, reason = "the client's own error type")]
impl Rig {
    /// A client holding a new API key of alice's, made as `body` asks, with her passkey.
    async fn key_client(&mut self, body: Value) -> Result<Client, calimero_client::Error> {
        let req = Request::new(Method::POST, "auth/apikeys").json(body);
        let made = self.alice.transport().confirmed(req, &mut self.pk).await?;
        let client = self.c.client(1);
        client.use_api_key(made["key"].as_str().unwrap()).await;
        Ok(client)
    }

    /// `client`'s capped start of `pipeline` on `app`: the run's id.
    async fn capped_start(
        &self,
        client: &Client,
        app: &str,
        pipeline: &str,
    ) -> Result<String, calimero_client::Error> {
        let body = json!({ "maxCost": AMPLE_COST.to_string() });
        let started = client.start_pipeline_run_with(app, pipeline, body).await?;
        Ok(started["run"].as_str().unwrap().to_owned())
    }
}

/// The status and code of a refusal.
fn refused<T: std::fmt::Debug>(r: Result<T, calimero_client::Error>) -> (u16, String) {
    match r {
        Err(calimero_client::Error::Api { status, code, .. }) => (status, code),
        other => panic!("not refused: {other:?}"),
    }
}

fn not_this_key() -> (u16, String) {
    (403, "FORBIDDEN".to_owned())
}

fn no_such_run() -> (u16, String) {
    (404, "NOT_FOUND".to_owned())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_starts_reads_and_cancels_the_pipeline_it_names() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();

    let e = key.estimate_pipeline(&rig.app, "slow", json!({})).await;
    let _estimate = e.unwrap();
    let run = rig.capped_start(&key, &rig.app, "slow").await.unwrap();
    let seen = key.pipeline_run(&rig.app, &run).await.unwrap();
    assert_eq!(seen["caller"]["kind"], "apiKey", "{seen}");
    let newer = rig.start_run("empty", json!({}), json!({})).await;
    let listed = key.apps().pipelines_list(&rig.app, Some("1")).await;
    let listed: Value = wire(listed.unwrap());
    assert_eq!(
        listed["runs"][0]["id"],
        json!(run),
        "past {newer}: {listed}"
    );
    let mut events = Box::pin(key.pipeline_run_events(&rig.app, &run).await.unwrap());
    assert!(events.next().await.is_some(), "the run's snapshot");
    let e = key.pipeline_receipt(&rig.app, &run).await;
    assert_eq!(refused(e).1, "RUN_NOT_ENDED");
    let _c = key.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    rig.ended(&run).await;
    let again = json!({ "maxCost": AMPLE_COST.to_string() });
    let _retried = key.retry_pipeline_run(&rig.app, &run, again).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_reaches_no_other_pipeline() {
    // With no job node the run keeps going, so every route has a run it could act on.
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let going = rig.start_run("empty", json!({}), json!({})).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();
    let app = &rig.app;

    let e = rig.capped_start(&key, app, "empty").await;
    assert_eq!(refused(e), not_this_key(), "start");
    let e = key.estimate_pipeline(app, "empty", json!({})).await;
    assert_eq!(refused(e), not_this_key(), "estimate");
    let e = key.pipeline_run(app, &going).await;
    assert_eq!(refused(e), no_such_run(), "read");
    let e = key.pipeline_receipt(app, &going).await;
    assert_eq!(refused(e), no_such_run(), "receipt");
    let e = key.pipeline_run_events(app, &going).await.map(|_| ());
    assert_eq!(refused(e), no_such_run(), "events");
    let again = json!({ "maxCost": AMPLE_COST.to_string() });
    let e = key.retry_pipeline_run(app, &going, again).await;
    assert_eq!(refused(e), no_such_run(), "retry");
    let e = key.cancel_pipeline_run(app, &going).await;
    assert_eq!(refused(e), no_such_run(), "cancel");
    let listed = key.pipeline_runs(app).await.unwrap();
    assert_eq!(
        listed["runs"],
        json!([]),
        "only runs of the key's pipelines"
    );
    assert_eq!(rig.run(&going).await["cancelRequested"], false);
    assert_eq!(rig.runs().await.len(), 1, "nothing was started");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_reaches_no_other_app_and_nothing_else() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    let body = json!({ "name": "second", "package": "com.test.job", "version": "1.0.0" });
    let second = rig.alice.apps().create(typed(body)).await.unwrap().app_id;
    let body = json!({ "apps": [rig.app, site], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();
    let unnamed = rig.capped_start(&key, &second, "slow").await;
    assert_eq!(refused(unnamed), not_this_key(), "another app");

    let args = json!({ "key": "k", "value": "v" });
    let e = key.apps().call(&site, "set", Some(args), None, None).await;
    assert_eq!(refused(e), not_this_key(), "an app method");
    let args = json!({ "key": "k" });
    let e = key.apps().view(&site, "get", Some(args), None, None).await;
    assert_eq!(refused(e), not_this_key(), "an app view");
    let e = key.upload_bytes(&rig.app, b"doc".to_vec()).await;
    assert_eq!(refused(e).0, 403, "a file upload");
    let only = (403, "PIPELINE_KEY_ONLY".to_owned());
    assert_eq!(refused(key.auth().me().await), only, "the account");
    assert_eq!(
        refused(key.apps().get(&rig.app).await),
        only,
        "an app's record"
    );
    let e = key.auth().alias_set("mine", &rig.app).await;
    assert_eq!(refused(e), only, "an alias");
    let e = key.package_pipelines("com.test.job", "1.0.0").await;
    assert_eq!(refused(e), only, "a release");
}

/// A pipeline key calls no app method; naming `__blob` lets it upload the files it starts runs over.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_calls_only_the_methods_it_also_names() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let up = key.upload_bytes(&rig.app, b"doc".to_vec()).await.unwrap();
    let body = json!({
        "inputs": { "docs": [up["id"]] }, "maxCost": AMPLE_COST.to_string()
    });
    let _run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let e = rig.capped_start(&key, &rig.app, "slow").await;
    assert_eq!(refused(e), not_this_key(), "another pipeline");
}

/// `__blob` on a pipeline key uploads, and reads only the files its pipelines' runs took in or
/// made: not another run's files, nor a file someone else uploaded, and it deletes none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_with_blob_reaches_only_its_pipelines_files() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let id = |up: &Value| up["id"].as_str().unwrap().to_owned();

    let theirs = id(&rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap());
    let other = rig
        .start_run("small", json!({ "docs": [theirs] }), json!({}))
        .await;
    let other = output_ids(&rig.ended(&other).await, "each");
    assert!(!other.is_empty(), "the other pipeline made files");

    let mine = id(&key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap());
    let body = json!({ "inputs": { "docs": [mine] }, "maxCost": AMPLE_COST.to_string() });
    let run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let made = output_ids(&rig.ended(run["run"].as_str().unwrap()).await, "b");

    let listed: Value = wire(key.apps().files_list(&rig.app).await.unwrap());
    let listed: Vec<&str> = listed["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    for file in &made {
        assert!(listed.contains(&file.as_str()), "its own file {file}");
        key.apps().file_info(&rig.app, file).await.unwrap();
    }
    let bytes = key.export_file(&rig.app, &made[0]).await.unwrap();
    assert!(!bytes.is_empty(), "its run's output reads");
    let e = key.apps().file_info(&rig.app, &mine).await;
    assert_eq!(refused(e).0, 404, "its own upload a run took in is held");
    for file in other.iter().chain([&theirs]) {
        assert!(!listed.contains(&file.as_str()), "listed {file}");
        let e = key.apps().file_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "info of {file}");
        let e = key.export_file(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "export of {file}");
        let e = key.apps().blob_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "blob info of {file}");
        let e = key.apps().blob_download(&rig.app, file, None).await;
        assert_eq!(refused(e).0, 404, "download of {file}");
    }
    let blobs: Value = wire(key.apps().blob_list(&rig.app).await.unwrap());
    let blobs = blobs["blobs"].as_array().unwrap();
    assert!(blobs
        .iter()
        .all(|b| !other.contains(&b["id"].as_str().unwrap().to_owned())));

    for file in made.iter().chain(&other).chain([&mine, &theirs]) {
        let e = key.apps().blob_delete(&rig.app, file).await;
        assert_eq!(refused(e).0, 403, "a pipeline key deletes {file}");
        let e = key.apps().blob_revoke(&rig.app, file).await;
        assert_eq!(refused(e).0, 403, "a pipeline key revokes {file}");
    }
    key.apps().file_info(&rig.app, &made[0]).await.unwrap();
}

/// The status a `GET` of `path` answers.
async fn status_of(client: &Client, path: String) -> u16 {
    let req = Request::new(Method::GET, path);
    client
        .transport()
        .send(req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// A pipeline key starts, retries and starts again over its own upload, though a run holds it; the
/// person's upload a run holds is refused to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_names_its_own_upload_again_and_not_the_persons() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let start = |docs: &str| {
        let body = json!({ "inputs": { "docs": [docs] }, "maxCost": AMPLE_COST.to_string() });
        key.start_pipeline_run_with(&rig.app, "chain", body)
    };
    let first = start(&mine).await.unwrap();
    let first = first["run"].as_str().unwrap().to_owned();
    let _done = rig.ended(&first).await;
    let again = start(&mine).await;
    assert!(
        again.is_ok(),
        "a second start over its own upload: {again:?}"
    );
    let cost = json!({ "maxCost": AMPLE_COST.to_string() });
    let retry = key.retry_pipeline_run(&rig.app, &first, cost).await;
    assert!(retry.is_ok(), "a retry of the first run: {retry:?}");

    let theirs = rig.upload(b"the person's").await;
    let _held = rig
        .start_run("chain", json!({ "docs": [theirs.clone()] }), json!({}))
        .await;
    let e = start(&theirs).await;
    assert_eq!(
        refused(e),
        (410, "INPUT_EXPIRED".to_owned()),
        "the person's"
    );
}

/// A pipeline key starts a run only over files its pipelines already took in or made, or that
/// it uploaded itself: a file id it merely knows is not a way to read someone else's file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_takes_in_only_files_it_may_reach() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let theirs = rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap();
    let theirs = theirs["id"].as_str().unwrap().to_owned();
    let start = |docs: &str| {
        let body = json!({ "inputs": { "docs": [docs] }, "maxCost": AMPLE_COST.to_string() });
        key.start_pipeline_run_with(&rig.app, "chain", body)
    };
    let e = start(&theirs).await;
    assert_eq!(
        refused(e),
        (410, "INPUT_EXPIRED".to_owned()),
        "someone else's file"
    );
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
    let e = key.export_file(&rig.app, &theirs).await;
    assert_eq!(refused(e).0, 404, "and it is no more readable");

    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let run = start(&mine).await.unwrap();
    let done = rig.ended(run["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let made = output_ids(&done, "b");
    let again = start(&made[0]).await;
    again.unwrap();
    assert_eq!(
        rig.runs().await.len(),
        2,
        "its own upload and its run's final output"
    );
}

/// A pipeline key's uploads are bounded; a person's are not held to its cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_keys_uploads_are_bounded() {
    let mut rig = Rig::start(&[]).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let over = 2u64 << 30;
    let e = key.apps().upload_begin(&rig.app, over).await;
    assert_eq!(
        refused(e),
        (429, "KEY_UPLOAD_LIMIT".to_owned()),
        "past the key's bytes"
    );
    let begun = rig.alice.apps().upload_begin(&rig.app, over).await;
    assert_ne!(
        begun
            .map(|_| ())
            .map_err(|e| e.code().map(str::to_owned))
            .err(),
        Some(Some("KEY_UPLOAD_LIMIT".to_owned())),
        "a person is not held to it"
    );
}

/// The deprecated run log route and the file segments are files' routes: a pipeline key reaches
/// neither another file's segments nor a run's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_reaches_no_segment_or_log_it_may_not() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let theirs = rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap();
    let theirs = theirs["id"].as_str().unwrap().to_owned();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let body = json!({ "inputs": { "docs": [mine] }, "maxCost": AMPLE_COST.to_string() });
    let run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let done = rig.ended(run["run"].as_str().unwrap()).await;

    let made = output_ids(&done, "b").remove(0);
    let segment = |id: &str| format!("apps/{}/files/{id}/segments/0", rig.app);
    assert_eq!(
        status_of(&key, segment(&theirs)).await,
        404,
        "another file's segment"
    );
    assert_eq!(
        status_of(&key, segment(&made)).await,
        200,
        "its run's output's segment"
    );
    let logs = format!("apps/{}/runs/{}/logs", rig.app, step_run(&done, "a"));
    assert_eq!(status_of(&key, logs.clone()).await, 403, "a run's log");
    assert_eq!(
        status_of(&rig.alice, logs).await,
        200,
        "a person's is unchanged"
    );
}

/// Begins from one key, all at once, never hold more than its cap: the check and the session
/// are one step.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_begins_of_one_key_stay_within_its_cap() {
    let mut rig = Rig::start(&[]).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let size = 400u64 << 20;
    let begins = (0..4).map(|_| key.apps().upload_begin(&rig.app, size));
    let results = futures_util::future::join_all(begins).await;
    let admitted = results.iter().filter(|r| r.is_ok()).count();
    assert!(
        admitted <= 2,
        "{admitted} begins of 400 MiB passed a 1 GiB cap"
    );
    assert!(admitted >= 1, "the cap still admits what fits");
}

/// A file read by a key checks its reach with the leader once per export, not per segment.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_segment_of_an_authorised_export_does_not_rescan() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let body = json!({ "inputs": { "docs": [mine] }, "maxCost": AMPLE_COST.to_string() });
    let run = key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let done = rig.ended(run["run"].as_str().unwrap()).await;
    let made = output_ids(&done, "b").remove(0);

    let before = calimero_node::testing::key_scans();
    let _bytes = key.export_file(&rig.app, &made).await.unwrap();
    for _ in 0..5 {
        let path = format!("apps/{}/files/{made}/segments/0", rig.app);
        assert_eq!(status_of(&key, path).await, 200);
    }
    let scans = calimero_node::testing::key_scans() - before;
    assert_eq!(
        scans, 1,
        "one scan for the export and none for its segments"
    );
}

/// A key reaches nothing until a run of its pipelines takes a file in or makes it: whether it has
/// no runs yet or a leader that does not list files (an older one) answers, a file is a 404, never
/// a 503 to retry and never every file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_with_no_files_listed_reaches_none() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let key = rig.key_client(body).await.unwrap();
    let mine = key.upload_bytes(&rig.app, b"mine".to_vec()).await.unwrap();
    let mine = mine["id"].as_str().unwrap().to_owned();
    let theirs = rig
        .alice
        .upload_bytes(&rig.app, b"theirs".to_vec())
        .await
        .unwrap();
    let theirs = theirs["id"].as_str().unwrap().to_owned();
    for (why, file) in [
        ("its own upload, before any run", &mine),
        ("another's", &theirs),
    ] {
        let e = key.apps().file_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "no runs yet: {why}");
    }
    let listed: Value = wire(key.apps().files_list(&rig.app).await.unwrap());
    assert!(listed["files"].as_array().unwrap().is_empty(), "{listed}");

    for url in &rig.c.urls {
        calimero_node::testing::ignore_file_ids(url, true);
    }
    for file in [&mine, &theirs] {
        let e = key.apps().file_info(&rig.app, file).await;
        assert_eq!(refused(e).0, 404, "a leader that lists no files");
    }
    let listed: Value = wire(key.apps().files_list(&rig.app).await.unwrap());
    assert!(listed["files"].as_array().unwrap().is_empty(), "{listed}");
    for url in &rig.c.urls {
        calimero_node::testing::ignore_file_ids(url, false);
    }
}

/// The list the API answers keeps only the runs the key reaches, whatever the leader sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_run_list_is_filtered_again_by_the_api() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let key = rig.key_client(body).await.unwrap();
    let theirs = rig.start_run("empty", json!({}), json!({})).await;
    let mine = rig.capped_start(&key, &rig.app, "slow").await.unwrap();
    let _c = rig
        .alice
        .cancel_pipeline_run(&rig.app, &mine)
        .await
        .unwrap();
    for url in &rig.c.urls {
        calimero_node::testing::list_every_run(url, true);
    }
    let listed: Value = wire(key.pipeline_runs(&rig.app).await.unwrap());
    let ids: Vec<&str> = listed["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [mine.as_str()], "not {theirs}: {listed}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_by_an_api_key_needs_a_max_cost() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let unscoped = rig.key_client(json!({})).await.unwrap();
    let scoped = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let scoped = rig.key_client(scoped).await.unwrap();
    let required = (400, "MAX_COST_REQUIRED".to_owned());
    for key in [&unscoped, &scoped] {
        let e = key
            .start_pipeline_run(&rig.app, "slow", json!({}), json!({}))
            .await;
        assert_eq!(refused(e), required);
    }
    assert!(rig.runs().await.is_empty(), "the refusals logged nothing");

    // A person's start is not held to a cap, and an unscoped key still reaches every pipeline.
    let person = rig.start_run("slow", json!({}), json!({})).await;
    let capped = rig.capped_start(&unscoped, &rig.app, "empty").await;
    let _run = capped.unwrap();
    let _c = rig
        .alice
        .cancel_pipeline_run(&rig.app, &person)
        .await
        .unwrap();
    rig.ended(&person).await;
    let e = unscoped
        .retry_pipeline_run(&rig.app, &person, json!({}))
        .await;
    assert_eq!(refused(e), required, "a retry is a start");
    let _person = rig
        .alice
        .retry_pipeline_run(&rig.app, &person, json!({}))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_by_an_app_needs_a_max_cost() {
    let mut rig = Rig::start(&[]).await;
    let site = rig.calling_app("site").await;
    rig.link(&site).await;
    let args = json!({ "app": rig.app, "pipeline": "slow", "inputs": {} });
    let e = rig
        .alice
        .apps()
        .call(&site, "pipelineStart", Some(args), None, None)
        .await
        .unwrap_err();
    assert_eq!(refusal(e).0, "MAX_COST_REQUIRED");
    assert!(rig.runs().await.is_empty(), "the refusal logged nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_scope_names_its_apps_and_pipelines() {
    let mut rig = Rig::start(&[]).await;
    let app = rig.app.clone();
    let many: Vec<String> = (0..65).map(|i| format!("p{i}")).collect();
    for (body, why) in [
        (json!({ "pipelines": ["slow"] }), "no apps"),
        (
            json!({ "apps": [], "pipelines": ["slow"] }),
            "an empty app list",
        ),
        (json!({ "apps": [app], "pipelines": [] }), "no pipeline"),
        (json!({ "apps": [app], "pipelines": [""] }), "an empty name"),
        (
            json!({ "apps": [app], "pipelines": ["a".repeat(65)] }),
            "a long name",
        ),
        (json!({ "apps": [app], "pipelines": many }), "too many"),
        (
            json!({ "apps": [app], "pipelines": ["slow"], "methods": ["*"] }),
            "every method",
        ),
        (
            json!({ "apps": [app], "pipelines": ["slow"], "methods": ["__blob", "set"] }),
            "an app method",
        ),
    ] {
        let e = rig.key_client(body).await.map(|_| ());
        assert_eq!(refused(e), (400, "BAD_PIPELINE_SCOPE".to_owned()), "{why}");
    }
    let listed = rig.alice.auth().apikey_list().await.unwrap();
    assert!(listed.keys.is_empty(), "no refused key was made");
    let body = json!({ "apps": [app], "pipelines": ["slow"] });
    let _key = rig.key_client(body).await.unwrap();
    let listed: Value = wire(rig.alice.auth().apikey_list().await.unwrap());
    assert_eq!(listed["keys"][0]["pipelines"], json!(["slow"]), "{listed}");
}

/// A node of an earlier release would take a pipeline key as one for every method, so none is
/// made until the cluster version brings `pipelineKeyScope`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_waits_for_the_cluster_version() {
    let mut rig = Rig::start_with(&[], |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let req = Request::new(Method::POST, "auth/apikeys").json(body.clone());
    let e = rig.alice.transport().json(req).await;
    assert_eq!(
        refused(e),
        (409, "FEATURE_NOT_ACTIVE".to_owned()),
        "before the passkey is asked"
    );
    let _plain = rig.key_client(json!({})).await.unwrap();

    calimero_node::testing::advertise_cluster_version(&rig.c.urls[2], None);
    let _key = rig.key_client(body).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_ends_with_its_accounts_access_and_when_revoked() {
    let mut rig = Rig::start(&[]).await;
    set_prices(&rig).await;
    let org: Value = wire(rig.alice.apps().get(&rig.app).await.unwrap());
    let org = org["org"].as_str().unwrap().to_owned();
    let (bob, mut bpk) = signed_up(&rig.c, 1, "bob").await;
    let invite = rig
        .alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut rig.pk))
        .await
        .unwrap();
    let _joined = bob.orgs().invite_redeem(&invite.token).await.unwrap();
    let body = json!({ "apps": [rig.app], "pipelines": ["slow"] });
    let req = Request::new(Method::POST, "auth/apikeys").json(body);
    let made = bob.transport().confirmed(req, &mut bpk).await.unwrap();
    let key = rig.c.client(2);
    key.use_api_key(made["key"].as_str().unwrap()).await;
    let run = rig.capped_start(&key, &rig.app, "slow").await.unwrap();

    let bob_id = bob.auth().me().await.unwrap().account_id;
    let _gone = rig
        .alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut rig.pk))
        .await
        .unwrap();
    let e = rig.capped_start(&key, &rig.app, "slow").await;
    assert_eq!(refused(e).0, 404, "a removed member's key starts");
    let e = key.pipeline_run(&rig.app, &run).await;
    assert_eq!(refused(e).0, 404, "a removed member's key reads");
    let e = key.cancel_pipeline_run(&rig.app, &run).await;
    assert_eq!(refused(e).0, 404, "a removed member's key cancels");

    let key_id = made["keyId"].as_str().unwrap();
    let _revoked = bob
        .auth()
        .apikey_revoke(key_id, Some(&mut bpk))
        .await
        .unwrap();
    let e = key.pipeline_runs(&rig.app).await;
    assert_eq!(refused(e).0, 401, "a revoked key");
    assert_eq!(rig.runs().await.len(), 1);
}

fn step_run(v: &Value, step: &str) -> String {
    let runs = v["steps"][step]["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "step {step} has exactly one run: {v}");
    runs[0].as_str().unwrap().to_owned()
}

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

/// A second member of the app's organization, signed up on node `node`.
async fn member(rig: &mut Rig, node: usize, name: &str) -> Client {
    member_with_passkey(rig, node, name).await.0
}

/// [`member`], with the passkey that signs the member's own confirmations.
async fn member_with_passkey(
    rig: &mut Rig,
    node: usize,
    name: &str,
) -> (Client, SoftAuthenticator) {
    let org = wire(rig.alice.apps().get(&rig.app).await.unwrap())["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let (member, pk) = signed_up(&rig.c, node, name).await;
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
    let _r = member.orgs().invite_redeem(&token).await.unwrap();
    (member, pk)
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
    // The starter is the owner here, and the key is its own; a member who did not start the run
    // does not list or export even the final output (`a_runs_final_outputs_are_listed_and_exported_to_its_readers_only`).
    assert_hidden(&rig, &bob, &b_out).await;
    for (who, client) in [("starter", &rig.alice), ("member", &bob), ("key", &key)] {
        let listed = client.apps().files_list(&rig.app).await.map(wire).unwrap();
        let shown: &[String] = if who == "member" {
            &[]
        } else {
            std::slice::from_ref(&b_out)
        };
        assert_eq!(listed_files(listed), shown, "{who} lists");
        for held in [&file, &a_out] {
            let e = client.export_file(&rig.app, held).await.unwrap_err();
            assert_eq!(e.code(), Some("NOT_FOUND"), "{who} exports {held}: {e}");
            let e = client
                .apps()
                .exports_segment(&rig.app, held, "0")
                .await
                .unwrap_err();
            assert_eq!(e.code(), Some("NOT_FOUND"), "{who} reads a segment: {e}");
        }
        if who != "member" {
            let got = client.export_file(&rig.app, &b_out).await.unwrap();
            assert_eq!(got.len(), INPUT_LEN, "{who} exports the final output");
        }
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

fn step_runs(v: &Value, step: &str) -> Vec<String> {
    v["steps"][step]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_owned())
        .collect()
}

fn output_ids(v: &Value, step: &str) -> Vec<String> {
    v["steps"][step]["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_owned())
        .collect()
}

impl Rig {
    async fn uploads(&self, texts: &[String]) -> Vec<String> {
        let mut ids = Vec::new();
        for text in texts {
            ids.push(self.upload(text.as_bytes()).await);
        }
        ids
    }

    /// The result values of a step's runs, in item order.
    fn rest_of(&self, v: &Value, step: &str) -> (Vec<String>, Value) {
        (output_ids(v, step), v["steps"][step]["results"].clone())
    }

    fn active_runs(&self) -> usize {
        self.leader()
            .hosted(&self.app)
            .unwrap()
            .read_local(|m, _| m.active_runs().len())
    }

    /// The app's runs the system queue holds but has not granted.
    fn queued(&self) -> usize {
        self.leader().sys(|s| {
            let runs = s
                .compute
                .get(&self.app)
                .into_iter()
                .flat_map(|r| r.values());
            runs.filter(|slot| !slot.granted && !slot.refused).count()
        })
    }

    /// A queue timeout of seconds, not minutes: a run that has to wait for a place fails fast.
    fn short_queue_timeout(&self) {
        for n in self.c.nodes.iter().flatten() {
            n.node.set_compute_limits(ComputeLimits {
                queued_timeout: QUEUED_TIMEOUT,
                ..test_limits()
            });
        }
    }

    /// The pipeline run once it ended, and the most of the app's runs that waited in the system
    /// queue at once while it ran.
    async fn ended_queueing(&self, run: &str) -> (Value, usize) {
        let started = Instant::now();
        let mut most = 0;
        loop {
            most = most.max(self.queued());
            let v = self.run(run).await;
            if v["state"] != "running" {
                return (v, most);
            }
            assert!(started.elapsed() < WAIT, "the run did not end: {v}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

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
        retry_of: None,
        limits: Default::default(),
        key: None,
        secret_params: Default::default(),
        final_steps: None,
        retention: None,
        run_key: None,
        restrict_outputs: false,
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

fn cached(v: &Value, step: &str) -> bool {
    v["steps"][step]["cached"] == json!(true)
}

/// A rerun with one parameter changed runs only the steps that parameter reaches; the others are
/// answered from the step cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn rerunning_with_one_changed_param_runs_only_the_steps_it_reaches() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    let docs = json!({ "docs": [file] });
    let first = rig
        .start_run("partial", docs.clone(), json!({ "p": "one" }))
        .await;
    let first = rig.ended(&first).await;
    assert_eq!(first["state"], "succeeded", "{first}");
    assert!(!cached(&first, "a") && !cached(&first, "b"), "{first}");
    assert_eq!(rig.all_records().len(), 3);

    let second = rig
        .start_run("partial", docs.clone(), json!({ "p": "two" }))
        .await;
    let second = rig.ended(&second).await;
    assert_eq!(second["state"], "succeeded", "{second}");
    assert!(cached(&second, "a"), "a does not read p: {second}");
    assert!(!cached(&second, "b") && !cached(&second, "c"), "{second}");
    assert_eq!(rig.all_records().len(), 5, "only b and c ran");
    let a_run = step_runs(&second, "a");
    assert!(
        rig.leader()
            .hosted(&rig.app)
            .unwrap()
            .read_local(|m, _| m.run_record(&a_run[0]))
            .is_none(),
        "a cached step has no run record, so no usage"
    );
    assert_eq!(output_ids(&second, "a"), output_ids(&first, "a"));

    let third = rig.start_run("partial", docs, json!({ "p": "one" })).await;
    let third = rig.ended(&third).await;
    assert_eq!(third["state"], "succeeded", "{third}");
    for step in ["a", "b", "c"] {
        assert!(cached(&third, step), "{step}: {third}");
    }
    assert_eq!(rig.all_records().len(), 5, "no run record at all");
    assert_eq!(third["steps"]["c"]["result"], first["steps"]["c"]["result"]);
}

/// A start or retry sent again with its idempotency key, as a CI job does after a timeout, answers
/// the run the first one started; the same key with another body is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_repeated_with_its_idempotency_key_is_the_same_run() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    let start = |body: Value| rig.alice.start_pipeline_run_with(&rig.app, "partial", body);
    let reused = |e: calimero_client::Error| matches!(&e, calimero_client::Error::Api { status: 409, code, .. } if code == "IDEMPOTENCY_KEY_REUSED");
    let body =
        json!({ "inputs": { "docs": [file] }, "params": { "p": "one" }, "idempotencyKey": "ci-1" });
    let first = start(body.clone()).await.unwrap();
    assert_eq!(
        start(body.clone()).await.unwrap(),
        first,
        "the same run, the same answer"
    );
    let run = first["run"].as_str().unwrap().to_owned();
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(
        start(body.clone()).await.unwrap(),
        first,
        "an ended run is still the same run"
    );

    let mut other = body.clone();
    other["params"]["p"] = json!("two");
    assert!(reused(start(other).await.unwrap_err()));

    let mut keyless = body.clone();
    let _key = keyless.as_object_mut().unwrap().remove("idempotencyKey");
    let fresh = start(keyless).await.unwrap();
    assert_ne!(fresh["run"], first["run"], "no key, a new run");
    let _ended = rig.ended(fresh["run"].as_str().unwrap()).await;

    let retry = json!({ "idempotencyKey": "ci-2" });
    let once = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, retry.clone())
        .await
        .unwrap();
    let twice = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, retry)
        .await
        .unwrap();
    assert_eq!(once, twice, "a repeated retry is the same run");
    assert_eq!(once["retryOf"], json!(run));
    let as_start = json!({ "inputs": { "docs": [file] }, "idempotencyKey": "ci-2" });
    assert!(
        reused(start(as_start).await.unwrap_err()),
        "a retry's key is not a start's"
    );
    let both = json!({ "inputs": { "docs": [file] }, "idempotencyKey": "ci-3" });
    let (x, y) = tokio::join!(start(both.clone()), start(both));
    assert_eq!(
        x.unwrap(),
        y.unwrap(),
        "two starts racing with one key are one run"
    );
    for bad in [String::new(), "k".repeat(257)] {
        let body = json!({ "inputs": { "docs": [file] }, "idempotencyKey": bad });
        let err = start(body).await.unwrap_err();
        assert!(
            matches!(&err, calimero_client::Error::Api { status: 400, code, .. } if code == "BAD_IDEMPOTENCY_KEY"),
            "{err:?}"
        );
    }
}

/// A key whose run the app has dropped starts a new run: the old run's step runs, which the app
/// keeps longer than the run itself, never collide with the new run's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_whose_run_was_dropped_starts_a_new_run() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    let keyed = json!({ "inputs": { "docs": [file] }, "idempotencyKey": "ci-1" });
    let start =
        |name: &'static str, body: Value| rig.alice.start_pipeline_run_with(&rig.app, name, body);
    let first = start("fresh", keyed.clone()).await.unwrap();
    let first = first["run"].as_str().unwrap().to_owned();
    assert_eq!(rig.ended(&first).await["state"], "succeeded");
    for _ in 0..FINISHED_PIPELINE_RUNS_KEPT / MAX_ACTIVE_PIPELINE_RUNS {
        let batch = (0..MAX_ACTIVE_PIPELINE_RUNS)
            .map(|_| start("partial", json!({ "inputs": { "docs": [file] } })));
        for filler in futures_util::future::join_all(batch).await {
            let _ended = rig.ended(filler.unwrap()["run"].as_str().unwrap()).await;
        }
    }
    let dropped = rig.alice.pipeline_run(&rig.app, &first).await;
    assert!(dropped.is_err(), "the first run is dropped: {dropped:?}");

    let again = start("fresh", keyed).await.unwrap();
    let again = again["run"].as_str().unwrap().to_owned();
    assert_ne!(again, first, "a new run under a new id");
    let done = rig.ended(&again).await;
    assert_eq!(done["state"], "succeeded", "{done}");
}

/// A `secret` param reaches the job, a retry and the step cache, while the run view and the
/// receipt show only its keyed hash.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_secret_param_reaches_the_job_but_not_the_view_or_the_receipt() {
    let mut rig = Rig::start(&[JOB_A]).await;
    // The rig's bundle is at its pipeline cap: a v2 release carries this one.
    let v2 = calimero_app_build::with_abi(&rig.compute, &{
        let mut abi = calimero_app_build::abi_of(&rig.compute).unwrap().unwrap();
        abi["build"] = json!(2);
        abi
    })
    .unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let mpk = mpk_with_pipelines(
        "com.test.job",
        "2.0.0",
        None,
        Some(&v2),
        &[("pipelines/salted.yaml", SALTED)],
        &key,
    );
    let _installed = rig.alice.packages().upload(mpk, None).await.unwrap();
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
    let salt = "pepper-7f3a9c";
    let first = rig
        .start_run("salted", json!({}), json!({ "salt": salt }))
        .await;
    let done = rig.ended(&first).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(
        done["steps"]["a"]["result"],
        json!([salt, "plain"]),
        "the job got it"
    );
    assert_eq!(done["secretParams"], json!(["salt"]), "{done}");
    assert_eq!(done["params"]["tag"], "plain");
    let shown = done["params"]["salt"]["hmacSha256"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(shown.len(), 64, "{done}");
    assert!(!done["params"].to_string().contains(salt), "{done}");

    let answer = rig.alice.pipeline_receipt(&rig.app, &first).await.unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, &first, &answer)
        .await
        .unwrap();
    assert_eq!(receipt.params["salt"], json!({ "hmacSha256": shown }));
    assert!(!serde_json::to_string(&answer).unwrap().contains(salt));

    let retried = rig
        .alice
        .retry_pipeline_run(&rig.app, &first, json!({}))
        .await
        .unwrap();
    let again = rig.ended(retried["run"].as_str().unwrap()).await;
    assert_eq!(again["state"], "succeeded", "{again}");
    assert!(cached(&again, "a"), "the same salt hits the cache: {again}");
    assert_eq!(again["steps"]["a"]["result"], json!([salt, "plain"]));
    assert_ne!(
        again["params"]["salt"]["hmacSha256"],
        json!(shown),
        "a hash per run"
    );

    let keyed = json!({ "params": { "salt": salt }, "idempotencyKey": "ci-s" });
    let start = || {
        rig.alice
            .start_pipeline_run_with(&rig.app, "salted", keyed.clone())
    };
    let once = start().await.unwrap();
    assert_eq!(
        start().await.unwrap(),
        once,
        "a repeated key is the same run"
    );
}

/// A step with `cache: false` runs every time, never answered from the step cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_step_with_cache_false_always_runs() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"some document").await;
    for n in 1..=2 {
        let run = rig
            .start_run("fresh", json!({ "docs": [file] }), json!({}))
            .await;
        let done = rig.ended(&run).await;
        assert_eq!(done["state"], "succeeded", "{done}");
        assert!(!cached(&done, "a"), "{done}");
        assert_eq!(rig.all_records().len(), n, "run {n} ran the step");
    }
}

/// A `forEach` step run again over the same items answers each one from the step cache instead of
/// starting a run for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_reuses_its_cached_items() {
    let rig = Rig::start(&[JOB_A]).await;
    let files = rig
        .uploads(&["item one".to_owned(), "item two".to_owned()])
        .await;
    let first = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let first = rig.ended(&first).await;
    assert_eq!(first["state"], "succeeded", "{first}");
    assert_eq!(first["steps"]["each"]["cachedItems"], 0);
    assert_eq!(rig.all_records().len(), 2);
    let again = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let again = rig.ended(&again).await;
    assert_eq!(again["state"], "succeeded", "{again}");
    assert!(cached(&again, "each"), "{again}");
    assert_eq!(again["steps"]["each"]["cachedItems"], 2);
    assert_eq!(rig.rest_of(&again, "each"), rig.rest_of(&first, "each"));
    assert_eq!(rig.all_records().len(), 2, "no new run");
}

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

/// The operator's prices, signed as mdma does: `check` then costs 2020 per run at worst.
/// Sets the operator's price table, once per rig.
async fn set_prices(rig: &Rig) {
    if rig.priced.swap(true, Ordering::SeqCst) {
        return;
    }
    let ops = rig.c.client(0);
    ops.use_api_key("ops-secret").await;
    let table = json!({ "table": {
        "version": 1, "fuelPerVcpuSecond": 1_000_000_000, "vcpuSecond": 100, "gibSecond": 10,
        "connectorGib": 0, "storageGibMonth": 0, "egressGib": 0,
    } });
    common::ops_signed(&ops, "ops/prices", table).await.unwrap();
}

const CHECK_RUN_COST: u64 = 2020; // 20 vCPU-seconds at 100 and 2 GiB-seconds at 10

async fn start_capped(rig: &Rig, files: &[String], max_cost: u64) -> Value {
    let body = json!({ "inputs": { "docs": files }, "maxCost": max_cost.to_string() });
    rig.alice
        .start_pipeline_run_with(&rig.app, "costed", body)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn max_cost_without_a_price_table_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"one").await;
    let body = json!({ "inputs": { "docs": [file] }, "maxCost": "1000" });
    let err = rig
        .alice
        .start_pipeline_run_with(&rig.app, "costed", body)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("NO_PRICE_TABLE"), "{err}");
    assert!(matches!(
        err,
        calimero_client::Error::Api { status: 409, .. }
    ));
    assert!(rig.alice.pipeline_runs(&rig.app).await.unwrap()["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    let body = json!({ "inputs": { "docs": [file] }, "maxCost": "many" });
    set_prices(&rig).await;
    let err = rig
        .alice
        .start_pipeline_run_with(&rig.app, "costed", body)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("BAD_MAX_COST"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_stops_admitting_before_it_crosses_its_cost_cap() {
    // Places for a wave of four, so the cap and not the queue is what holds the step back.
    let rig = Rig::start(&[JOB_A, JOB_A + 1, JOB_A + 2]).await;
    set_prices(&rig).await;
    let mut files = Vec::new();
    for i in 0..6 {
        files.push(rig.upload(format!("document {i}").as_bytes()).await);
    }
    // Below one run's worst case the step starts nothing and fails with the cap.
    let probe = start_capped(&rig, &files, 1).await;
    assert_eq!(probe["worstCase"], json!((20 * CHECK_RUN_COST).to_string()));
    let none = rig.ended(probe["run"].as_str().unwrap()).await;
    assert_eq!(none["state"], "failed", "{none}");
    assert_eq!(none["steps"]["each"]["reason"], "COST_CAP", "{none}");
    assert_eq!(none["steps"]["each"]["runs"], json!([]), "{none}");
    assert_eq!(none["costSoFar"], "0", "{none}");

    // Three worst cases fit, six items need more: exactly three runs are created.
    let max_cost = 3 * CHECK_RUN_COST;
    let started = start_capped(&rig, &files, max_cost).await;
    let run = started["run"].as_str().unwrap();
    let done = rig.ended(run).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["steps"]["each"]["status"], "failed", "{done}");
    assert_eq!(done["steps"]["each"]["reason"], "COST_CAP", "{done}");
    assert_eq!(done["steps"]["each"]["runs"].as_array().unwrap().len(), 3);
    let linked = |r: &RunRecord| r.pipeline.as_ref().is_some_and(|l| l.run == run);
    assert_eq!(rig.all_records().iter().filter(|r| linked(r)).count(), 3);
    let so_far: u64 = done["costSoFar"].as_str().unwrap().parse().unwrap();
    assert!(so_far > 0 && so_far <= max_cost, "{done}");
    assert_eq!(done["cost"]["maxCost"], json!(max_cost.to_string()));
    assert_eq!(done["cost"]["priceVersion"], 1);
    assert_eq!(done["steps"]["each"]["cost"], done["costSoFar"], "{done}");
}

/// On a pool too small for a wide wave, finished runs count at what they used, so the same cap that
/// stops a wide wave at three runs lets the step finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_held_to_its_pool_can_finish_under_a_cap_a_wide_wave_crosses() {
    let rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let mut files = Vec::new();
    for i in 0..6 {
        files.push(rig.upload(format!("document {i}").as_bytes()).await);
    }
    let max_cost = 3 * CHECK_RUN_COST;
    let started = start_capped(&rig, &files, max_cost).await;
    let done = rig.ended(started["run"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let so_far: u64 = done["costSoFar"].as_str().unwrap().parse().unwrap();
    assert!(so_far <= max_cost, "{done}");
}

/// The compute runs a pipeline run made, by item index.
fn runs_of(rig: &Rig, run: &str) -> Vec<(u32, RunRecord)> {
    let mut runs: Vec<(u32, RunRecord)> = rig
        .all_records()
        .into_iter()
        .filter_map(|r| {
            let link = r.pipeline.clone()?;
            (link.run == run).then_some((link.index, r))
        })
        .collect();
    runs.sort_by_key(|(i, _)| *i);
    runs
}

/// A retry with raised limits reruns only the items that failed: the done ones hit the step cache,
/// whose key leaves the limits out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_with_raised_limits_reruns_only_the_failed_items() {
    let rig = Rig::start(&[JOB_A]).await;
    let mut files = Vec::new();
    for i in 0..4 {
        files.push(rig.upload(format!("small {i}").as_bytes()).await);
    }
    for i in 1..=2u8 {
        files.push(rig.upload(&vec![i; 1024 * 1024]).await);
    }
    // 50M of fuel is plenty for a few bytes and short of a mebibyte (about 100M).
    let first = rig
        .start_run("raise", json!({ "docs": files }), json!({}))
        .await;
    let done = rig.ended(&first).await;
    assert_eq!(done["state"], "succeededWithFailures", "{done}");
    assert_eq!(done["steps"]["each"]["failedItems"], 2, "{done}");
    let made = runs_of(&rig, &first);
    assert_eq!(made.len(), 6);
    let failed: Vec<u32> = made
        .iter()
        .filter(|(_, r)| {
            matches!(
                r.final_.as_ref().map(|f| f.outcome),
                Some(FinalOutcome::Failed { .. })
            )
        })
        .map(|(i, _)| *i)
        .collect();
    assert_eq!(failed, [4, 5]);

    let retried = rig
        .alice
        .retry_pipeline_run(
            &rig.app,
            &first,
            json!({ "limits": { "each": { "fuel": 400_000_000u64 } } }),
        )
        .await
        .unwrap();
    assert_eq!(retried["retryOf"], json!(first));
    let second = retried["run"].as_str().unwrap().to_owned();
    let done = rig.ended(&second).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["retryOf"], json!(first), "{done}");
    assert_eq!(done["steps"]["each"]["cachedItems"], 4, "{done}");
    let again: Vec<u32> = runs_of(&rig, &second).iter().map(|(i, _)| *i).collect();
    assert_eq!(again, [4, 5], "only the failed items ran again");
    assert_eq!(
        done["steps"]["each"]["outputs"].as_array().unwrap().len(),
        6
    );
}

/// A failed run is retried long after it ended: its record still holds its inputs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_failed_run_is_retried_after_an_unreferenced_file_would_expire() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![7u8; 1024 * 1024]).await;
    let first = rig
        .start_run("strict", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&first).await;
    assert_eq!(done["state"], "failed", "{done}");

    rig.c
        .advance_all(i64::try_from(BLOB_IDLE_MS).unwrap() + 1000);
    // Any later entry expires what nothing refers to.
    let _other = rig.upload(b"a later file").await;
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

/// Running out of fuel is deterministic: the item fails after one attempt instead of being retried
/// as a lost attempt on another job node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fuel_failure_is_not_retried_automatically() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![3u8; 1024 * 1024]).await;
    let run = rig
        .start_run("strict", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "failed", "{done}");
    let record = rig.record(&step_run(&done, "a"));
    assert_eq!(record.attempts.len(), 1, "one attempt");
    assert_eq!(
        record.final_.as_ref().map(|f| f.outcome),
        Some(FinalOutcome::Failed {
            reason: FailedReason::Fuel
        })
    );
    assert_eq!(runs_of(&rig, &run).len(), 1, "and no second run");
}

/// An item whose job node goes silent is lost and runs again on another job node, as one run of the
/// item, and is billed once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_item_is_retried_and_billed_once() {
    let mut rig = Rig::start(&[JOB_A, JOB_B]).await;
    // The stopped node's silence is a loss after 3 s here, not the 20 s a cluster waits.
    for n in rig.c.nodes.iter().flatten() {
        n.node.set_compute_limits(ComputeLimits {
            lost_after: Duration::from_secs(3),
            ..test_limits()
        });
    }
    set_prices(&rig).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let body = json!({ "inputs": { "docs": [file] }, "maxCost": "1000000000" });
    let started = rig
        .alice
        .start_pipeline_run_with(&rig.app, "metered", body)
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap().to_owned();
    let item = format!("{run}.a.0");
    rig.until("an attempt is assigned", async || {
        let records = rig.all_records();
        records
            .iter()
            .any(|r| r.run == item && !r.attempts.is_empty())
    })
    .await;
    let first = rig.record(&item).attempts[0].node;
    let at = rig.jobs.iter().position(|j| j.id == first).unwrap();
    rig.jobs.remove(at).running.stop().await;

    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let record = rig.record(&item);
    assert_eq!(
        record.attempts.len(),
        2,
        "a second attempt on the other node"
    );
    assert_ne!(record.attempts[1].node, first);
    assert_eq!(runs_of(&rig, &run).len(), 1, "one run for the item");
    let usage = record.final_.as_ref().unwrap().usage;
    let table = calimero_pipeline::PriceTable {
        version: 1,
        fuel_per_vcpu_second: 1_000_000_000,
        vcpu_second: 100,
        gib_second: 10,
        connector_gib: 0,
        storage_gib_month: 0,
        egress_gib: 0,
    };
    let caps = calimero_pipeline::Caps {
        fuel: record.caps.fuel,
        memory_mib: record.caps.memory_mib,
        wall_secs: record.caps.wall_secs,
    };
    let once = calimero_pipeline::priced_cost(
        usage.fuel,
        usage.gib_micros,
        usage.cpu_micros,
        caps,
        &table,
    );
    assert!(once > 0);
    assert_eq!(
        done["costSoFar"],
        json!(once.to_string()),
        "billed once: {done}"
    );
}

/// A retry of a run that has not ended is refused `409 STILL_RUNNING`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn retrying_a_running_run_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let err = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("STILL_RUNNING"), "{err}");
    assert!(matches!(
        err,
        calimero_client::Error::Api { status: 409, .. }
    ));
    let _ok = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    let _ended = rig.ended(&run).await;
    let err = rig
        .alice
        .retry_pipeline_run(&rig.app, "nope", json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, calimero_client::Error::Api { status: 404, .. }),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn limits_a_retry_may_not_take_are_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![3u8; 1024 * 1024]).await;
    let run = rig
        .start_run("strict", json!({ "docs": [file] }), json!({}))
        .await;
    let _done = rig.ended(&run).await;
    for (limits, code) in [
        (
            json!({ "a": { "fuel": 20_000_000_001u64 } }),
            "LIMIT_EXCEEDS_CAP",
        ),
        (json!({ "a": { "wallSecs": 61 } }), "LIMIT_EXCEEDS_CAP"),
        (json!({ "zz": { "fuel": 1 } }), "BAD_LIMITS"),
        (json!({ "a": { "fuel": 0 } }), "BAD_LIMITS"),
    ] {
        let err = rig
            .alice
            .retry_pipeline_run(&rig.app, &run, json!({ "limits": limits }))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some(code), "{limits}: {err}");
        assert!(matches!(
            err,
            calimero_client::Error::Api { status: 400, .. }
        ));
    }
    assert_eq!(
        rig.alice.pipeline_runs(&rig.app).await.unwrap()["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// A retry runs the pipeline of the original run's release, not the one the app was upgraded to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_keeps_the_original_release_after_an_upgrade() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; 4096]).await;
    let first = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let original = rig.ended(&first).await;
    assert_eq!(original["state"], "succeeded", "{original}");

    let pipelines = [("pipelines/chain.yaml", CHAIN_V2)];
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let mpk = mpk_with_pipelines(
        "com.test.job",
        "1.0.1",
        None,
        Some(&rig.compute),
        &pipelines,
        &key,
    );
    rig.alice.packages().upload(mpk, None).await.unwrap();
    rig.alice
        .apps()
        .upgrade(
            &rig.app,
            typed(json!({ "version": "1.0.1" })),
            Some(&mut rig.pk),
        )
        .await
        .unwrap();
    let fresh = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let now = rig.ended(&fresh).await;
    assert_eq!(
        now["version"], "1.0.1",
        "a new start uses the upgraded release: {now}"
    );
    assert!(now["steps"].get("d").is_some(), "{now}");

    let retried = rig
        .alice
        .retry_pipeline_run(&rig.app, &first, json!({}))
        .await
        .unwrap();
    let second = retried["run"].as_str().unwrap();
    let done = rig.ended(second).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["version"], "1.0.0", "{done}");
    assert_eq!(done["hash"], original["hash"], "{done}");
    assert!(
        done["steps"].get("d").is_none(),
        "the old definition: {done}"
    );
    assert_eq!(
        done["steps"]["a"]["cached"], false,
        "an intermediate is computed again, never taken from another run: {done}"
    );
}

const VIA_MODULE: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: via-module
inputs:
  docs: { kind: files }
steps:
  a: { module: com.test.module@1.0.0, method: digest, inputs: [inputs.docs] }
  b: { method: digest, inputs: [a.outputs] }
";

/// A step runs the code of another installed package, while the files, the payer and the usage
/// stay the calling app's: the module only supplies the component.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_step_runs_another_packages_module_under_the_callers_keys_and_payer() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let module = calimero_app_build::with_abi(&rig.compute, &{
        let mut abi = calimero_app_build::abi_of(&rig.compute).unwrap().unwrap();
        abi["build"] = json!(7);
        abi
    })
    .unwrap();
    let _module = rig
        .alice
        .packages()
        .upload(
            common::mpk_parts(
                "com.test.module",
                "1.0.0",
                None,
                Some(&module),
                "0.1.0",
                &key,
            ),
            None,
        )
        .await
        .unwrap();
    let _user = rig
        .alice
        .packages()
        .upload(
            mpk_with_pipelines(
                "com.test.job",
                "2.0.0",
                None,
                Some(&rig.compute),
                &[("pipelines/via-module.yaml", VIA_MODULE)],
                &key,
            ),
            None,
        )
        .await
        .unwrap();
    let _up = rig
        .alice
        .apps()
        .upgrade(
            &rig.app,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut rig.pk),
        )
        .await
        .unwrap();

    let file = rig.upload(&vec![5u8; 4096]).await;
    let run = rig
        .start_run("via-module", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(
        done["modules"],
        json!({ "com.test.module@1.0.0": sha256_hex(&module) }),
        "{done}"
    );

    let (own, theirs) = (sha256_hex(&rig.compute), sha256_hex(&module));
    let a = rig.record(&step_run(&done, "a"));
    let b = rig.record(&step_run(&done, "b"));
    assert_eq!(a.compute_bundle.as_deref(), Some(theirs.as_str()));
    assert_eq!(b.compute_bundle.as_deref(), Some(own.as_str()));
    // Billed, owned and sealed as the app's: the module's package never appears in the record.
    assert_eq!(
        (a.bundle.as_str(), a.owner.as_str()),
        (own.as_str(), b.owner.as_str())
    );
    // The app's organization (its owner's personal one) pays.
    let org = rig.leader().sys(|s| s.apps[&rig.app].org.clone());
    assert_eq!(
        done["payer"],
        json!(org),
        "the app's payer, never the module package's: {done}"
    );

    let outputs = done["steps"]["a"]["outputs"].as_array().unwrap();
    assert!(!outputs.is_empty(), "{done}");
    for output in outputs {
        let id = output["id"].as_str().unwrap();
        let held = rig
            .leader()
            .hosted(&rig.app)
            .unwrap()
            .read_local(|m, _| m.file_sha256(id));
        assert!(
            held.is_some(),
            "the module's output {id} is a file of the app"
        );
    }

    // A retry keeps the pinned module.
    let retried = rig
        .alice
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await
        .unwrap();
    let again = rig.ended(retried["run"].as_str().unwrap()).await;
    assert_eq!(again["state"], "succeeded", "{again}");
    assert_eq!(again["modules"], done["modules"], "{again}");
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

/// What the customer checks: the receipt is signed by an attested node, every step's run has a
/// proof, and the outputs the run view lists are the ones the receipt names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_finished_run_has_a_receipt_signed_by_an_attested_node() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(&vec![5u8; INPUT_LEN]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");

    let answer = rig.alice.pipeline_receipt(&rig.app, &run).await.unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, &run, &answer)
        .await
        .unwrap();
    assert_eq!(
        (receipt.app.as_str(), receipt.run.as_str()),
        (rig.app.as_str(), run.as_str())
    );
    assert_eq!(receipt.state, "succeeded");
    assert_eq!(receipt.pipeline, "chain");
    assert_eq!(receipt.release, "1.0.0");
    assert_eq!(receipt.modules["self"], sha256_hex(&rig.compute));
    assert_eq!(receipt.inputs["docs"].len(), 1);
    assert_eq!(receipt.inputs["docs"][0].id, file);
    assert_eq!(
        receipt.inputs["docs"][0].size,
        u64::try_from(INPUT_LEN).unwrap()
    );

    let hex64 = |s: &Option<String>| {
        s.as_ref()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    for step in ["a", "b", "c"] {
        let runs = &receipt.steps[step].runs;
        assert_eq!(runs.len(), 1, "{step}");
        let calimero_client::receipt::RunEntry::Ran(proof) = &runs[0] else {
            panic!("step {step} ran");
        };
        assert!(
            hex64(&proof.job_key) && hex64(&proof.assignment_digest),
            "{proof:?}"
        );
        assert!(hex64(&proof.report_sha256), "{proof:?}");
        assert_eq!(proof.outcome, "done");
        assert_eq!(proof.run, step_run(&done, step));
        let listed: Vec<(String, u64, String)> = done["steps"][step]["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                (
                    o["id"].as_str().unwrap().to_owned(),
                    o["size"].as_u64().unwrap(),
                    o["sha256"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let named: Vec<(String, u64, String)> = proof
            .outputs
            .iter()
            .map(|o| (o.id.clone(), o.size, o.sha256.clone()))
            .collect();
        assert_eq!(named, listed, "step {step}");
    }

    // A downloaded output hashes to what the receipt names.
    let calimero_client::receipt::RunEntry::Ran(b) = &receipt.steps["b"].runs[0] else {
        panic!("b ran");
    };
    let bytes = rig
        .alice
        .export_file(&rig.app, &b.outputs[0].id)
        .await
        .unwrap();
    assert_eq!(sha256_hex(&bytes), b.outputs[0].sha256);

    // Each job report is signed by a job key the receipt carries the job node's attestation of.
    assert_eq!(receipt.version, 2);
    for step in ["a", "b", "c"] {
        let calimero_client::receipt::RunEntry::Ran(proof) = &receipt.steps[step].runs[0] else {
            panic!("step {step} ran");
        };
        assert!(proof.job.is_some(), "{proof:?}");
        let key = proof.job_key.as_deref().unwrap();
        let doc = &receipt.job_attestations[key];
        assert_eq!(
            (doc.job_key.as_deref(), Some(doc.node)),
            (Some(key), proof.node)
        );
        assert_eq!(
            doc.cluster_identity.as_deref(),
            Some(receipt.cluster.as_str())
        );
    }

    // The chain ran on one job node: only the first step's attempt carried its attestation, and
    // the later ones found it already kept for this pipeline run.
    let carried: Vec<bool> = ["a", "b", "c"]
        .iter()
        .map(|s| {
            rig.record(&step_run(&done, s)).attempts[0]
                .job_attestation
                .is_some()
        })
        .collect();
    assert_eq!(carried, [true, false, false]);

    // A version this node does not know is refused, a value past u32 included.
    for version in [3, 99, 1 << 40] {
        let e = rig
            .alice
            .apps()
            .pipeline_receipt_receipt(&rig.app, &run, Some(version))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("BAD_VERSION"), "{version}: {e}");
    }

    // Unasked, the node answers the signed receipt without job evidence, which is no proof of
    // what the jobs did.
    let plain = rig
        .alice
        .apps()
        .pipeline_receipt_receipt(&rig.app, &run, None)
        .await
        .unwrap();
    assert_eq!(plain.receipt["version"], 1);
    assert!(
        plain.receipt.get("jobAttestations").is_none(),
        "{}",
        plain.receipt
    );
    assert!(plain.receipt["steps"]["a"]["runs"][0].get("job").is_none());
    let plain: calimero_client::receipt::ReceiptAnswer =
        serde_json::from_value(serde_json::to_value(&plain).unwrap()).unwrap();
    let e = rig
        .alice
        .verify_receipt(&rig.app, &run, &plain)
        .await
        .expect_err("a receipt without job evidence passed");
    assert!(e.to_string().contains("version 1"), "{e}");

    // Another node's key, or an edited receipt, does not verify.
    let mut forged = answer.clone();
    forged.receipt["state"] = json!("failed");
    assert!(rig
        .alice
        .verify_receipt(&rig.app, &run, &forged)
        .await
        .is_err());
}

/// While a replica runs an older release the leader records no job attestation (that replica
/// would drop it), so the run's receipt carries none and is refused, never passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_assigned_while_a_replica_is_behind_has_a_receipt_that_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    for n in rig.c.nodes.iter().flatten() {
        n.node.set_replica_behind(true);
    }
    let file = rig.upload(b"one input").await;
    let run = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let answer = rig.alice.pipeline_receipt(&rig.app, &run).await.unwrap();
    assert!(
        answer.receipt.get("jobAttestations").is_none(),
        "{}",
        answer.receipt
    );
    let e = rig
        .alice
        .verify_receipt(&rig.app, &run, &answer)
        .await
        .expect_err("a receipt without its job's attestation passed");
    assert!(e.to_string().contains("no attestation"), "{e}");
}

/// A pipeline run that has not ended answers `RUN_NOT_ENDED` for its receipt, never a partial one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_running_run_has_no_receipt_yet() {
    let rig = Rig::start(&[JOB_A]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let e = rig
        .alice
        .pipeline_receipt(&rig.app, &run)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("RUN_NOT_ENDED"), "{e}");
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
    let _done = rig.ended(&run).await;
    let answer = rig.alice.pipeline_receipt(&rig.app, &run).await.unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, &run, &answer)
        .await
        .unwrap();
    assert_eq!(receipt.state, "cancelled");
    let calimero_client::receipt::RunEntry::Ran(a) = &receipt.steps["a"].runs[0] else {
        panic!("a ran");
    };
    assert!(
        ["cancelled", "failed:cancelled"].contains(&a.outcome.as_str()),
        "{a:?}"
    );
}

/// An item answered from the step cache has no step-run proof: its receipt marks it cached, with its
/// cache key, rather than leaving it out or naming a proof that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fan_out_with_cached_items_marks_them_cached_in_its_receipt() {
    use calimero_client::receipt::RunEntry;
    let rig = Rig::start(&[JOB_A]).await;
    let files = rig
        .uploads(&["item one".to_owned(), "item two".to_owned()])
        .await;
    let first = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let _first = rig.ended(&first).await;
    let again = rig
        .start_run("small", json!({ "docs": files }), json!({}))
        .await;
    let again = rig.ended(&again).await;
    assert!(cached(&again, "each"), "{again}");

    let again_id = again["id"].as_str().unwrap();
    let answer = rig
        .alice
        .pipeline_receipt(&rig.app, again_id)
        .await
        .unwrap();
    let receipt = rig
        .alice
        .verify_receipt(&rig.app, again_id, &answer)
        .await
        .unwrap();
    let runs = &receipt.steps["each"].runs;
    assert_eq!(runs.len(), 2, "{runs:?}");
    for (i, r) in runs.iter().enumerate() {
        match r {
            RunEntry::Cached(c) => {
                assert_eq!((c.index, c.cached), (u32::try_from(i).unwrap(), true));
                assert_eq!(c.cache_key.len(), 64);
            }
            RunEntry::Ran(p) => panic!("item {i} ran: {p:?}"),
        }
    }
    let first_answer = rig.alice.pipeline_receipt(&rig.app, &first).await.unwrap();
    let first_receipt = rig
        .alice
        .verify_receipt(&rig.app, &first, &first_answer)
        .await
        .unwrap();
    assert!(
        first_receipt.steps["each"]
            .runs
            .iter()
            .all(|r| matches!(r, RunEntry::Ran(_))),
        "the first run ran its items"
    );
}

/// A node could answer one run's receipt for another: both are signed by an attested replica of
/// the app, so only the run the receipt names tells them apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_runs_receipt_is_refused() {
    let rig = Rig::start(&[JOB_A]).await;
    let file = rig.upload(b"one input").await;
    let first = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let _first = rig.ended(&first).await;
    let second = rig
        .start_run("small", json!({ "docs": [file] }), json!({}))
        .await;
    let _second = rig.ended(&second).await;

    let first_answer = rig.alice.pipeline_receipt(&rig.app, &first).await.unwrap();
    let e = rig
        .alice
        .verify_receipt(&rig.app, &second, &first_answer)
        .await
        .expect_err("a receipt of the first run passed as the second's");
    assert!(
        e.to_string()
            .contains(&format!("is for run {first}, not {second}")),
        "{e}"
    );
    let ok = rig
        .alice
        .verify_receipt(&rig.app, &first, &first_answer)
        .await;
    assert!(ok.is_ok(), "{ok:?}");
}

/// A pipeline run's receipt is only for those who handle the app's files, even on an app an `anyone`
/// grant opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stranger_cannot_read_a_receipt() {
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
    let run = rig
        .alice
        .start_pipeline_run(&public, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _c = rig.alice.cancel_pipeline_run(&public, &run).await.unwrap();
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let e = bob.pipeline_receipt(&public, &run).await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
}

/// `POST .../pipeline-runs/{run}/export` as `client`: the status and the answer.
async fn export_run(client: &Client, app: &str, run: &str) -> (u16, Value) {
    let recipient = hex::encode(calimero_sealed::wrap::export_keypair().1);
    let path = format!("apps/{app}/pipeline-runs/{run}/export");
    let req = Request::new(Method::POST, path).json(json!({ "recipient": recipient }));
    let resp = client.transport().send(req).await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

/// How many single-file exports of `id` the node answers before it refuses one.
async fn single_exports_left(client: &Client, app: &str, id: &str) -> usize {
    let recipient = hex::encode(calimero_sealed::wrap::export_keypair().1);
    for n in 0..60 {
        if let Err(e) = client.apps().exports_export(app, id, &recipient).await {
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

/// A member of the app's organization exports a run another member started once the owner grants
/// it to them, until removed.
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
    assert_eq!(status, 403, "a member who did not start the run: {answer}");
    let account = bob.auth().me().await.unwrap().account_id;
    assert_eq!(
        set_reader_on(&app, &rig.alice, &run, &account, true).await,
        200
    );
    let (status, answer) = export_run(&bob, &app, &run).await;
    assert_eq!(
        status, 200,
        "a member the owner granted the run to: {answer}"
    );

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

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn subscribers_are_bounded() {
    let rig = Rig::start(&[JOB_A]).await;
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
    let _c = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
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

const GHOSTLY: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: ghostly
steps:
  a: { method: ghost }
  b: { method: digest, module: com.nope@1.0.0 }
  c: { method: digest, limits: { fuel: 99999999999999 } }
";

const STILL_OK: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: still-ok
steps:
  a: { method: digest }
";

fn system_applied(rig: &Rig) -> u64 {
    rig.c.nodes[0].as_ref().unwrap().node.system.applied()
}

fn error_keys(answer: &Value) -> Vec<(String, String)> {
    let mut keys: Vec<_> = answer["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["path"].as_str().unwrap().to_owned(),
                e["code"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    keys.sort();
    keys
}

/// Validating reports every error with its path and code at once, and logs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn validate_reports_every_error_with_its_path_and_writes_nothing() {
    let rig = Rig::start(&[]).await;
    let before = system_applied(&rig);
    let against =
        |source: &str| json!({ "source": source, "package": "com.test.job", "version": "1.0.0" });

    let answer = rig.alice.validate_pipeline(against(GHOSTLY)).await.unwrap();
    assert_eq!(answer["ok"], false, "{answer}");
    let keys = error_keys(&answer);
    assert_eq!(
        keys,
        [
            ("steps.a.method", "UNKNOWN_METHOD"),
            ("steps.b.module", "UNKNOWN_MODULE"),
            ("steps.c.limits.fuel", "LIMIT_EXCEEDS_CAP"),
        ]
        .map(|(p, c)| (p.to_owned(), c.to_owned()))
    );
    assert!(answer["errors"][0]["message"].is_string());

    // Installing the same source answers the same paths and codes.
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let refused = rig
        .alice
        .packages()
        .upload(
            mpk_with_pipelines(
                "com.test.job",
                "1.0.1",
                None,
                Some(&rig.compute),
                &[("pipelines/ghostly.yaml", GHOSTLY)],
                &key,
            ),
            None,
        )
        .await
        .unwrap_err();
    let mut installed: Vec<_> = refused
        .details()
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["path"].as_str().unwrap().to_owned(),
                d["code"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    installed.sort();
    assert_eq!(keys, installed);

    // Without a release only the structure is judged, with the same shape of answer.
    let structural = rig
        .alice
        .validate_pipeline(json!({ "source": GHOSTLY.replace("name: ghostly\n", "") }))
        .await
        .unwrap();
    assert_eq!(structural["ok"], false, "{structural}");
    assert!(!structural["errors"].as_array().unwrap().is_empty());
    let plain = rig
        .alice
        .validate_pipeline(json!({ "source": GHOSTLY }))
        .await
        .unwrap();
    assert_eq!(plain["ok"], true, "no release, no method check: {plain}");

    assert_eq!(system_applied(&rig), before, "validating logged something");
}

/// Validating against a release checks steps against that release's compute methods and caps.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn validate_against_a_release_uses_its_methods_and_caps() {
    let rig = Rig::start(&[]).await;
    let against =
        |source: &str| json!({ "source": source, "package": "com.test.job", "version": "1.0.0" });
    let missing = rig
        .alice
        .validate_pipeline(against(&STILL_OK.replace("digest", "ghost")))
        .await
        .unwrap();
    assert_eq!(
        error_keys(&missing),
        [("steps.a.method".to_owned(), "UNKNOWN_METHOD".to_owned())]
    );

    // An input that declares more files than a start takes is refused before it ships.
    let wide = STILL_OK.replace(
        "steps:",
        "inputs:\n  docs: { kind: files, maxItems: 1025 }\nsteps:",
    );
    let wide = rig.alice.validate_pipeline(against(&wide)).await.unwrap();
    assert_eq!(
        error_keys(&wide),
        [(
            "inputs.docs.maxItems".to_owned(),
            "BAD_MAX_ITEMS".to_owned()
        )],
        "{wide}"
    );

    let ok = rig
        .alice
        .validate_pipeline(against(STILL_OK))
        .await
        .unwrap();
    assert_eq!(ok["ok"], true, "{ok}");
    assert_eq!(ok["errors"], json!([]));
    assert_eq!(ok["pipeline"]["name"], "still-ok");
    assert!(ok["worstCaseFuel"].is_string(), "{ok}");
    assert!(
        ok.get("worstCaseCost").is_none(),
        "no price table yet: {ok}"
    );

    set_prices(&rig).await;
    let priced = rig
        .alice
        .validate_pipeline(against(STILL_OK))
        .await
        .unwrap();
    assert!(
        priced["worstCaseCost"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 0
    );

    let half = rig
        .alice
        .validate_pipeline(json!({ "source": STILL_OK, "package": "com.test.job" }))
        .await
        .unwrap_err();
    assert_eq!(half.code(), Some("BAD_RELEASE"), "{half}");
}

/// Validating against a release the caller cannot see answers `404`, as for a missing release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn validate_a_release_the_caller_cannot_see_is_404() {
    let rig = Rig::start(&[]).await;
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let e = bob
        .validate_pipeline(json!({
            "source": STILL_OK, "package": "com.test.job", "version": "1.0.0"
        }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let ghost = rig
        .alice
        .validate_pipeline(json!({
            "source": STILL_OK, "package": "com.test.job", "version": "9.9.9"
        }))
        .await
        .unwrap_err();
    assert_eq!(ghost.code(), Some("NOT_FOUND"), "{ghost}");
    // Structure alone needs only a sign-in.
    assert_eq!(
        bob.validate_pipeline(json!({ "source": STILL_OK }))
            .await
            .unwrap()["ok"],
        true
    );
}

/// An estimate counts a run per batch of the inputs given, by ids or by counts alike, and states no
/// cost while the cluster has no price table.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn estimate_follows_the_input_count() {
    let rig = Rig::start(&[]).await;
    let ids: Vec<String> = (0..10u8).map(|i| format!("{i:02x}").repeat(32)).collect();
    let estimate = |body: Value| rig.alice.estimate_pipeline(&rig.app, "batched", body);

    let ten = estimate(json!({ "inputs": { "docs": ids } }))
        .await
        .unwrap();
    assert_eq!(ten["steps"]["each"]["runs"], "3", "{ten}");
    assert!(
        ten.get("cost").is_none() && ten.get("priceVersion").is_none(),
        "{ten}"
    );
    let counted = estimate(json!({ "counts": { "docs": 10 } })).await.unwrap();
    assert_eq!(counted, ten);
    let none = estimate(json!({})).await.unwrap();
    assert_eq!(
        none["steps"]["each"]["runs"], "5",
        "maxItems 20 over batch 4: {none}"
    );
    let over = estimate(json!({ "counts": { "docs": 500 } }))
        .await
        .unwrap();
    assert_eq!(over["steps"]["each"]["runs"], "5", "{over}");

    set_prices(&rig).await;
    let priced = estimate(json!({ "counts": { "docs": 10 } })).await.unwrap();
    assert_eq!(priced["cost"], (3 * CHECK_RUN_COST).to_string(), "{priced}");
    assert_eq!(priced["steps"]["each"]["cost"], priced["cost"]);
    assert_eq!(priced["priceVersion"], 1);

    for bad in [
        json!({ "inputs": { "docs": ["ab"] }, "counts": { "docs": 1 } }),
        json!({ "counts": { "nope": 1 } }),
    ] {
        let e = estimate(bad).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_INPUTS"), "{e}");
    }
    let e = rig
        .alice
        .estimate_pipeline(&rig.app, "ghost", json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NO_SUCH_PIPELINE"), "{e}");
    let runs = rig.alice.pipeline_runs(&rig.app).await.unwrap();
    assert_eq!(runs["runs"], json!([]), "an estimate started a run");
}

/// An `anyone` grant lets a stranger reach the app, not estimate its pipelines: estimating takes the
/// start's gate (`403 FORBIDDEN`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stranger_cannot_estimate_on_a_public_app() {
    let rig = Rig::start(&[]).await;
    let public = rig
        .alice
        .apps().create(typed(json!({ "name": "open", "package": "com.test.job", "version": "1.0.0", "grants": [{ "kind": "anyone" }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let e = bob
        .estimate_pipeline(&public, "batched", json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let mine = rig
        .alice
        .estimate_pipeline(&public, "batched", json!({}))
        .await
        .unwrap();
    assert_eq!(mine["steps"]["each"]["runs"], "5");
}

/// The blob records of `app`'s newest backup in `dir`, by file id, and whether it holds a run key.
fn backed_up_blobs(
    node: &Node,
    dir: &std::path::Path,
    app: &str,
) -> (std::collections::BTreeMap<String, BlobRecord>, bool) {
    let found = calimero_node::backup::find(dir, node.cluster_key(), app, None).unwrap();
    let (mut blobs, mut keyed) = (std::collections::BTreeMap::new(), false);
    calimero_log::read_snapshot_rows(
        node.cluster_key(),
        found.group,
        &found.snapshot_id,
        &found.path,
        |row| {
            if let calimero_log::PortableRow::Hidden { tag, key, value } = row {
                keyed |= tag == calimero_node::testing::RUN_KEY_ROWS;
                if tag == calimero_node::testing::BLOB_ROWS && key.len() == 32 {
                    let record: BlobRecord = serde_json::from_slice(&value).unwrap();
                    let _prev = blobs.insert(hex::encode(&key), record);
                }
            }
            Ok(())
        },
    )
    .unwrap();
    (blobs, keyed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_opens_a_runs_final_outputs_but_not_its_inputs_or_intermediates() {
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
        hosted.read_local(|m, _| m.run_key(&run)).is_some(),
        "the key lives on the cluster while the run's files are held"
    );
    let _written = leader.backup().await.unwrap();
    let dir = leader.config.backup_dir.clone().unwrap();
    let (blobs, keyed) = backed_up_blobs(leader, &dir, &rig.app);
    assert!(!keyed, "a run key is in the backup");

    let file_key = leader.app_file_key(&rig.app);
    let opens = |id: &str| {
        let seal = blobs[id].file.as_ref().expect("a sealed file");
        calimero_node::files::unwrap_key(&file_key, &rig.app, &seal.wrapped_key.0).is_ok()
    };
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
    assert!(!opens(&file), "the cluster's file key opens the input");
    assert!(!opens(intermediate[0]), "it opens the intermediate");
    assert!(opens(&finals[0]), "it does not open the final output");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_final_output_is_still_exported_after_the_runs_key_is_destroyed() {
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
    crate::harness::poll::eventually(WAIT, "the run's key was destroyed", || async {
        rig.c.advance_all(step);
        let held = rig
            .leader()
            .hosted(&rig.app)
            .unwrap()
            .read_local(|m, _| m.run_key(&run));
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

async fn account_id(client: &Client) -> String {
    wire(client.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A key of `owner` for the app, held by a client on node `node`.
async fn key_for(
    rig: &Rig,
    owner: &Client,
    pk: &mut SoftAuthenticator,
    node: usize,
    read_only: bool,
) -> Client {
    let key = owner
        .auth()
        .apikey_create(
            typed(json!({ "readOnly": read_only, "apps": [rig.app] })),
            Some(pk),
        )
        .await
        .map(|k| k.key)
        .unwrap();
    let client = rig.c.client(node);
    client.use_api_key(&key).await;
    client
}

/// The status a `PUT` (grant) or `DELETE` (revoke) of `account`'s read of `run` answers.
async fn set_reader(rig: &Rig, by: &Client, run: &str, account: &str, grant: bool) -> u16 {
    set_reader_on(&rig.app, by, run, account, grant).await
}

/// [`set_reader`] on the app `app`.
async fn set_reader_on(app: &str, by: &Client, run: &str, account: &str, grant: bool) -> u16 {
    let method = if grant { Method::PUT } else { Method::DELETE };
    let path = format!("apps/{app}/pipeline-runs/{run}/readers/{account}");
    let resp = by
        .transport()
        .send(Request::new(method, path))
        .await
        .unwrap();
    resp.status().as_u16()
}

/// What a reader without the run's rights sees: status, timing and step states, nothing the
/// run read or made.
fn assert_status_only(seen: &Value, who: &str) {
    let text = seen.to_string();
    for private in [
        "sha256",
        "size",
        "inputFiles",
        "\"outputs\"",
        "\"result\"",
        "\"results\"",
        "\"cost\"",
        "costSoFar",
        "fuel",
        "\"limits\"",
    ] {
        assert!(!text.contains(private), "{who} sees {private}: {text}");
    }
    for (name, step) in seen["steps"].as_object().unwrap() {
        assert!(
            step["reason"].is_null(),
            "{who} reads {name}'s text: {text}"
        );
    }
    assert_eq!(seen["inputs"], json!({}), "{who}: {text}");
    assert_eq!(seen["params"], json!({}), "{who}: {text}");
    assert!(seen["state"].is_string(), "{who}: {text}");
    assert!(seen["steps"]["b"]["status"].is_string(), "{who}: {text}");
}

fn assert_full(seen: &Value, who: &str) {
    let b = &seen["steps"]["b"];
    assert!(b["outputs"][0]["sha256"].is_string(), "{who}: {seen}");
    assert!(b["result"].is_array(), "{who}: {seen}");
    assert!(seen["inputFiles"].is_object(), "{who}: {seen}");
}

/// A run's final outputs, step text and results are read by the member who started it, the
/// app's owner and an account the owner granted that run to; every other member, and a
/// read-only key that did not start the run, sees its status, timing and step states.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_runs_outputs_text_and_results_are_read_by_its_starter_owner_and_grantees() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let (bob, mut bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let (carol, mut carol_pk) = member_with_passkey(&mut rig, 2, "carol").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let started = bob
        .start_pipeline_run(&rig.app, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap().to_owned();
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");

    let bob_key = key_for(&rig, &bob, &mut bob_pk, 0, false).await;
    let carol_key = key_for(&rig, &carol, &mut carol_pk, 1, true).await;
    for (who, client) in [("starter", &bob), ("owner", &rig.alice)] {
        assert_full(&client.pipeline_run(&rig.app, &run).await.unwrap(), who);
    }
    for (who, client) in [("member", &carol), ("member's read-only key", &carol_key)] {
        let seen = client.pipeline_run(&rig.app, &run).await.unwrap();
        assert_status_only(&seen, who);
        let listed = client.pipeline_runs(&rig.app).await.unwrap();
        assert_status_only(&listed["runs"][0], who);
    }
    // A key of the starter's account is the starter's own credential, not a second member's.
    let _keyed = bob_key.pipeline_run(&rig.app, &run).await.unwrap();

    let carol_id = account_id(&carol).await;
    assert_eq!(set_reader(&rig, &bob, &run, &carol_id, true).await, 403);
    assert_eq!(set_reader(&rig, &carol, &run, &carol_id, true).await, 403);
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        200
    );
    assert_full(
        &carol.pipeline_run(&rig.app, &run).await.unwrap(),
        "granted",
    );
    assert_full(
        &carol_key.pipeline_run(&rig.app, &run).await.unwrap(),
        "the grantee's own read-only key",
    );
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, false).await,
        200
    );
    assert_status_only(
        &carol.pipeline_run(&rig.app, &run).await.unwrap(),
        "revoked",
    );
}

/// The starter's API key reads its run in full; a key of another member does not, and neither
/// does that member's session.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_runs_starting_api_key_reads_it_and_another_members_key_does_not() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let (bob, mut bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let (carol, mut carol_pk) = member_with_passkey(&mut rig, 2, "carol").await;
    let bob_key = key_for(&rig, &bob, &mut bob_pk, 1, false).await;
    let carol_key = key_for(&rig, &carol, &mut carol_pk, 2, false).await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    set_prices(&rig).await;
    let body = json!({ "inputs": { "docs": [doc] }, "maxCost": "100000000" });
    let started = bob_key
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap();
    let run = started["run"].as_str().unwrap().to_owned();
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_full(&bob_key.pipeline_run(&rig.app, &run).await.unwrap(), "key");
    assert_full(
        &bob.pipeline_run(&rig.app, &run).await.unwrap(),
        "its account",
    );
    for (who, client) in [("carol's key", &carol_key), ("carol", &carol)] {
        let seen = client.pipeline_run(&rig.app, &run).await.unwrap();
        assert_status_only(&seen, who);
    }
    let e = carol
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "a retry reads the run: {e}");
}

/// A signed-in outsider on an `anyone` app sees a run's status and nothing it read or made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_outsider_on_an_open_app_sees_no_file_ids_hashes_or_fuel() {
    let rig = Rig::start(&[JOB_A]).await;
    let open = rig
        .alice
        .apps()
        .create(typed(json!({ "name": "open", "package": "com.test.job", "version": "1.0.0", "grants": [{ "kind": "anyone" }] })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let doc = rig
        .alice
        .upload_bytes(&open, vec![5u8; 4096])
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = rig
        .alice
        .start_pipeline_run(&open, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let (zed, _pk) = signed_up(&rig.c, 1, "zed").await;
    crate::harness::poll::eventually(WAIT, "the run ended", || async {
        let v = rig.alice.pipeline_run(&open, &run).await.unwrap();
        if v["state"] == "running" {
            Err(v)
        } else {
            Ok(v)
        }
    })
    .await;
    let seen = zed.pipeline_run(&open, &run).await.unwrap();
    assert_status_only(&seen, "outsider");
    let listed = zed.pipeline_runs(&open).await.unwrap();
    assert_status_only(&listed["runs"][0], "outsider");
}

/// A failed step's reason reaches the run's readers, in the run and in its event stream, and no
/// other member.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_failed_steps_reason_is_shown_to_readers_only_in_the_run_and_its_events() {
    use futures_util::StreamExt as _;
    let mut rig = Rig::start(&[JOB_A]).await;
    let (bob, _bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let carol = member(&mut rig, 2, "carol").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = bob
        .start_pipeline_run(&rig.app, "broken", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = rig.ended(&run).await;
    assert_eq!(done["steps"]["a"]["reason"], "fuel", "{done}");
    let own = bob.pipeline_run(&rig.app, &run).await.unwrap();
    assert_eq!(own["steps"]["a"]["reason"], "fuel", "{own}");
    let other = carol.pipeline_run(&rig.app, &run).await.unwrap();
    assert!(other["steps"]["a"]["reason"].is_null(), "{other}");
    assert_eq!(other["steps"]["a"]["status"], "failed", "{other}");

    let reasons = |client: Client| {
        let app = rig.app.clone();
        let run = run.clone();
        async move {
            let events = client.pipeline_run_events(&app, &run).await.unwrap();
            let all: Vec<PipelineEvent> = tokio::time::timeout(
                Duration::from_secs(10),
                Box::pin(events).collect::<Vec<_>>(),
            )
            .await
            .unwrap();
            all.into_iter()
                .filter_map(|e| match e {
                    PipelineEvent::Step(s) => s.reason,
                    PipelineEvent::Snapshot(s) => s.steps.into_iter().find_map(|s| s.reason),
                    _ => None,
                })
                .collect::<Vec<_>>()
        }
    };
    assert!(reasons(bob).await.contains(&"fuel".to_owned()));
    assert!(reasons(carol).await.is_empty());
}

/// The file `out` is, to `client`, as an id the app does not hold.
async fn assert_hidden(rig: &Rig, client: &Client, out: &str) {
    let listed = client.apps().files_list(&rig.app).await.map(wire).unwrap();
    assert!(!listed_files(listed).contains(&out.to_owned()), "listed");
    let e = client.export_file(&rig.app, out).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = client.apps().file_info(&rig.app, out).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = client
        .apps()
        .exports_segment(&rig.app, out, "0")
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// A run's final output is listed, described and exported for the run's readers only: its
/// starter, the owner and a granted account; to another member it is as an id the app does not
/// hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_runs_final_outputs_are_listed_and_exported_to_its_readers_only() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let bob = member(&mut rig, 1, "bob").await;
    let (carol, _pk) = member_with_passkey(&mut rig, 2, "carol").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = bob
        .start_pipeline_run(&rig.app, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let out = output_ids(&done, "b")[0].clone();

    for (who, client) in [("starter", &bob), ("owner", &rig.alice)] {
        let listed = client.apps().files_list(&rig.app).await.map(wire).unwrap();
        assert!(listed_files(listed).contains(&out), "{who} lists");
        let got = client.export_file(&rig.app, &out).await.unwrap();
        assert_eq!(got.len(), 4096, "{who} exports");
    }
    assert_hidden(&rig, &carol, &out).await;

    let carol_id = account_id(&carol).await;
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        200
    );
    let listed = carol.apps().files_list(&rig.app).await.map(wire).unwrap();
    assert!(
        listed_files(listed).contains(&out),
        "a granted account lists"
    );
    assert_eq!(carol.export_file(&rig.app, &out).await.unwrap().len(), 4096);
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, false).await,
        200
    );
    assert_hidden(&rig, &carol, &out).await;
}

/// A grant is an entry an earlier release cannot decode: it waits for the cluster version, and an
/// owner's refusal, a stranger's and an unknown run's each have their own answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_waits_for_the_cluster_version_and_is_the_owners_alone() {
    let mut rig = Rig::start_with(&[JOB_A], |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let carol = member(&mut rig, 1, "carol").await;
    let carol_id = account_id(&carol).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        409
    );
    calimero_node::testing::advertise_cluster_version(&rig.c.urls[2], None);
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        200
    );
    assert_eq!(
        set_reader(&rig, &rig.alice, "no-such-run", &carol_id, true).await,
        404
    );
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, "no-such-account", true).await,
        404
    );
    let (zed, _pk) = signed_up(&rig.c, 2, "zed").await;
    let long = "x".repeat(65);
    assert_eq!(set_reader(&rig, &rig.alice, &run, &long, false).await, 400);
    assert_eq!(
        set_reader(&rig, &rig.alice, &long, &carol_id, true).await,
        400
    );
    assert_eq!(set_reader(&rig, &carol, &run, &carol_id, false).await, 403);
    assert_eq!(set_reader(&rig, &zed, &run, &carol_id, false).await, 404);
}

/// A granted member the organization removes reads nothing of the run, granted or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_granted_member_removed_from_the_organization_reads_nothing() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let carol = member(&mut rig, 1, "carol").await;
    let carol_id = account_id(&carol).await;
    let org = wire(rig.alice.apps().get(&rig.app).await.unwrap())["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let doc = rig.upload(&vec![5u8; 4096]).await;
    let run = rig
        .start_run("chain", json!({ "docs": [doc] }), json!({}))
        .await;
    let _done = rig.ended(&run).await;
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        200
    );
    assert_full(
        &carol.pipeline_run(&rig.app, &run).await.unwrap(),
        "granted",
    );
    let _removed = rig
        .alice
        .orgs()
        .remove_member(&org, &carol_id, Some(&mut rig.pk))
        .await
        .unwrap();
    let e = carol.pipeline_run(&rig.app, &run).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// A pipeline step's compute run is the pipeline run's data: its file ids, hashes, usage and text
/// go to the pipeline run's readers only, in `GET /runs/{run}` and in the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_steps_compute_run_is_read_by_the_pipeline_runs_readers_only() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let bob = member(&mut rig, 1, "bob").await;
    let (carol, _pk) = member_with_passkey(&mut rig, 2, "carol").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = bob
        .start_pipeline_run(
            &rig.app,
            "chain",
            json!({ "docs": [doc.clone()] }),
            json!({}),
        )
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = rig.ended(&run).await;
    let step = step_runs(&done, "a")[0].clone();
    let a_out = output_ids(&done, "a")[0].clone();

    for (who, client) in [("starter", &bob), ("owner", &rig.alice)] {
        let seen = wire(client.apps().run(&rig.app, &step).await.unwrap());
        assert!(
            seen["final"]["outputs"][0]["sha256"].is_string(),
            "{who}: {seen}"
        );
        assert!(seen["inputs"][0]["sha256"].is_string(), "{who}: {seen}");
    }
    let seen = wire(carol.apps().run(&rig.app, &step).await.unwrap());
    let listed = wire(carol.apps().runs(&rig.app, None, None).await.unwrap());
    for (what, text) in [("run", seen.to_string()), ("list", listed.to_string())] {
        for private in ["sha256", &a_out, &doc] {
            assert!(
                !text.contains(private),
                "another member's {what} shows {private}: {text}"
            );
        }
    }
    assert_eq!(seen["state"], "done", "{seen}");
    assert_eq!(seen["inputs"], json!([]), "{seen}");
    assert_eq!(seen["caps"]["fuel"], 0, "{seen}");
    assert_eq!(seen["final"]["outputs"], json!([]), "{seen}");
    assert_eq!(seen["final"]["usage"]["fuel"], 0, "{seen}");

    let carol_id = account_id(&carol).await;
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        200
    );
    let seen = wire(carol.apps().run(&rig.app, &step).await.unwrap());
    assert!(
        seen["final"]["outputs"][0]["sha256"].is_string(),
        "granted: {seen}"
    );
}

/// A pipeline key of an organization's owner shares no run, even of a pipeline it does not name;
/// the owner's session and a plain key of the owner still do.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_grants_and_revokes_no_reader() {
    let mut rig = Rig::start(&[]).await;
    let carol = member(&mut rig, 1, "carol").await;
    let carol_id = account_id(&carol).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    let scoped = json!({ "apps": [rig.app], "pipelines": ["empty"] });
    let scoped = rig.key_client(scoped).await.unwrap();
    for grant in [true, false] {
        let status = set_reader(&rig, &scoped, &run, &carol_id, grant).await;
        assert_eq!(status, 403, "a pipeline key of the owner, grant={grant}");
    }
    let plain = rig.key_client(json!({ "apps": [rig.app] })).await.unwrap();
    assert_eq!(set_reader(&rig, &plain, &run, &carol_id, true).await, 200);
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, false).await,
        200
    );
}

/// A plain API key reads as its account does, so a member's key reads the member's own run; a
/// pipeline key stays the starter only of what it started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_plain_key_reads_as_its_account_and_a_pipeline_key_only_as_itself() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let (bob, mut bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = bob
        .start_pipeline_run(&rig.app, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _done = rig.ended(&run).await;
    let plain = key_for(&rig, &bob, &mut bob_pk, 1, true).await;
    assert_full(
        &plain.pipeline_run(&rig.app, &run).await.unwrap(),
        "plain key",
    );
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let req = Request::new(Method::POST, "auth/apikeys").json(body);
    let made = bob.transport().confirmed(req, &mut bob_pk).await.unwrap();
    let scoped = rig.c.client(2);
    scoped.use_api_key(made["key"].as_str().unwrap()).await;
    let seen = scoped.pipeline_run(&rig.app, &run).await.unwrap();
    assert_status_only(&seen, "a pipeline key of the starter's account");
}

/// A step's reason holds no control character in the run view and in the receipt that is signed,
/// whatever the log holds (the 512-byte cap is out of reach here: apply keeps a reason short).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_steps_reason_holds_no_control_character_in_the_run_and_its_receipt() {
    use calimero_node::component::{ComponentCmd, StepDecisionEntry, StepVerdict};
    let rig = Rig::start(&[]).await;
    let run = rig.start_run("slow", json!({}), json!({})).await;
    // Apply keeps the first characters of a reason, so the escape sits at its start.
    let reason = "\u{1b}[31mfailed\n".to_owned() + &"é".repeat(40);
    let cmd = ComponentCmd::PipelineStep(Box::new(StepDecisionEntry {
        run: run.clone(),
        step: "b".to_owned(),
        decision: StepVerdict::Failed { reason },
        ts_ms: 0,
    }));
    let bytes = serde_json::to_vec(&cmd).unwrap();
    let group = rig.leader().hosted(&rig.app).unwrap();
    let _logged = group
        .propose_led(|_, _, _| calimero_log::Proposal::Append(bytes.clone()))
        .await
        .unwrap();
    let _c = rig.alice.cancel_pipeline_run(&rig.app, &run).await.unwrap();
    let done = rig.ended(&run).await;
    let answer = rig.alice.pipeline_receipt(&rig.app, &run).await.unwrap();
    let shown = [
        done["steps"]["b"]["reason"].clone(),
        answer.receipt["steps"]["b"]["reason"].clone(),
    ];
    for (what, reason) in ["run", "receipt"].into_iter().zip(shown) {
        let text = reason
            .as_str()
            .unwrap_or_else(|| panic!("{what}: no reason in {done}"));
        assert!(
            text.len() <= 512,
            "the {what}'s reason is {} bytes",
            text.len()
        );
        assert!(
            text.chars().all(|c| !c.is_control()),
            "the {what}'s reason: {text:?}"
        );
        assert!(text.contains("[31mfailed"), "the {what}'s reason: {text:?}");
    }
}

/// A reader who does not handle the app's files (a granted account on an `anyone` app) gets the
/// output ids, as on master, and no size, hash or result.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_granted_outsider_gets_output_ids_but_no_sizes_or_hashes() {
    let rig = Rig::start(&[JOB_A]).await;
    let open = rig
        .alice
        .apps()
        .create(typed(json!({ "name": "open", "package": "com.test.job", "version": "1.0.0", "grants": [{ "kind": "anyone" }] })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let doc = rig
        .alice
        .upload_bytes(&open, vec![5u8; 4096])
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = rig
        .alice
        .start_pipeline_run(&open, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    crate::harness::poll::eventually(WAIT, "the run ended", || async {
        let v = rig.alice.pipeline_run(&open, &run).await.unwrap();
        if v["state"] == "running" {
            Err(v)
        } else {
            Ok(v)
        }
    })
    .await;
    let (zed, _pk) = signed_up(&rig.c, 1, "zed").await;
    let zed_id = account_id(&zed).await;
    let path = format!("apps/{open}/pipeline-runs/{run}/readers/{zed_id}");
    let resp = rig
        .alice
        .transport()
        .send(Request::new(Method::PUT, path))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let seen = zed.pipeline_run(&open, &run).await.unwrap();
    let out = &seen["steps"]["b"]["outputs"][0];
    assert!(out["id"].is_string(), "{seen}");
    for hidden in ["sha256", "size"] {
        assert!(
            out.get(hidden).is_none_or(Value::is_null),
            "{hidden}: {seen}"
        );
    }
    assert!(seen["steps"]["b"]["result"].is_null(), "{seen}");
}

/// A granted reader reads a run but does not act on it: a retry starts a new run on the same
/// inputs, so only the run's starter and the organization's owners retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_granted_reader_reads_a_run_but_does_not_retry_it() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let (bob, _bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let carol = member(&mut rig, 2, "carol").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = bob
        .start_pipeline_run(&rig.app, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _done = rig.ended(&run).await;
    let carol_id = account_id(&carol).await;
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        200
    );
    assert_full(
        &carol.pipeline_run(&rig.app, &run).await.unwrap(),
        "granted",
    );
    let e = carol
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "a reader does not retry: {e}");
    let _starter = bob
        .retry_pipeline_run(&rig.app, &run, json!({}))
        .await
        .unwrap();
}

/// A plain key of an account reads a run that account's pipeline key started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_plain_key_reads_a_run_its_accounts_pipeline_key_started() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let (bob, mut bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let req = Request::new(Method::POST, "auth/apikeys").json(body);
    let made = bob.transport().confirmed(req, &mut bob_pk).await.unwrap();
    let scoped = rig.c.client(2);
    scoped.use_api_key(made["key"].as_str().unwrap()).await;
    // A pipeline key reaches only the files it uploaded itself.
    let doc = scoped
        .upload_bytes(&rig.app, vec![5u8; 4096])
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({ "inputs": { "docs": [doc] }, "maxCost": "100000000" });
    let run = scoped
        .start_pipeline_run_with(&rig.app, "chain", body)
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _done = rig.ended(&run).await;
    let plain = key_for(&rig, &bob, &mut bob_pk, 1, true).await;
    assert_full(
        &plain.pipeline_run(&rig.app, &run).await.unwrap(),
        "plain key",
    );
    assert_full(&bob.pipeline_run(&rig.app, &run).await.unwrap(), "account");
}

/// A whole-run export is for the run's readers, as a single file's is: the starter, the owners
/// and a granted account; another member and a revoked reader are refused, and a pipeline key is
/// refused (the route needs `*`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_run_export_is_for_the_runs_readers_only() {
    let mut rig = Rig::start(&[JOB_A]).await;
    let (bob, mut bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let carol = member(&mut rig, 2, "carol").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = bob
        .start_pipeline_run(&rig.app, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = rig.ended(&run).await;
    let mut finals = output_ids(&done, "b");
    finals.sort();
    let plain = key_for(&rig, &bob, &mut bob_pk, 1, true).await;
    for (who, client) in [
        ("starter", &bob),
        ("owner", &rig.alice),
        ("the starter's plain key", &plain),
    ] {
        let (status, answer) = export_run(client, &rig.app, &run).await;
        assert_eq!(status, 200, "{who}: {answer}");
        assert_eq!(exported_ids(&answer), finals, "{who} gets the run's finals");
    }
    let (status, answer) = export_run(&carol, &rig.app, &run).await;
    assert_eq!(status, 403, "another member: {answer}");

    let carol_id = account_id(&carol).await;
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, true).await,
        200
    );
    let (status, answer) = export_run(&carol, &rig.app, &run).await;
    assert_eq!(status, 200, "a granted reader: {answer}");
    assert_eq!(
        set_reader(&rig, &rig.alice, &run, &carol_id, false).await,
        200
    );
    let (status, answer) = export_run(&carol, &rig.app, &run).await;
    assert_eq!(status, 403, "a revoked reader: {answer}");

    // The export route takes `*`, which no pipeline key has.
    let scoped = json!({ "apps": [rig.app], "pipelines": ["empty"] });
    let scoped = rig.key_client(scoped).await.unwrap();
    let (status, answer) = export_run(&scoped, &rig.app, &run).await;
    assert_eq!(status, 403, "a pipeline key: {answer}");

    let (status, answer) = export_run(&bob, &rig.app, "no-such-run").await;
    assert_eq!(status, 404, "a run that does not exist: {answer}");
    let going = bob
        .start_pipeline_run(&rig.app, "slow", json!({}), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, answer) = export_run(&carol, &rig.app, &going).await;
    assert_eq!(status, 403, "a non-reader of a running run: {answer}");
    let (status, answer) = export_run(&bob, &rig.app, &going).await;
    assert_eq!(status, 409, "its starter: {answer}");
}

/// An API key scoped to pipelines reads only what it started or was granted: an owner's key does
/// not read other members' runs by the owner's rule, and a second key of the same account does not
/// read the first key's run, while the account and its plain key do (receipts; a pipeline key has
/// no export).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_key_exports_and_reads_only_what_it_started() {
    let mut rig = Rig::start(&[JOB_A]).await;
    set_prices(&rig).await;
    let (bob, mut bob_pk) = member_with_passkey(&mut rig, 1, "bob").await;
    let doc = bob.upload_bytes(&rig.app, vec![5u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bobs = bob
        .start_pipeline_run(&rig.app, "chain", json!({ "docs": [doc] }), json!({}))
        .await
        .unwrap()["run"]
        .as_str()
        .unwrap()
        .to_owned();
    let _done = rig.ended(&bobs).await;

    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let owners_key = rig.key_client(body).await.unwrap();
    assert_eq!(
        receipt_status(&owners_key, &rig.app, &bobs).await,
        403,
        "an owner's pipeline key, another member's run"
    );
    let own = pipeline_key_run(&rig, &owners_key).await;
    assert_eq!(
        receipt_status(&owners_key, &rig.app, &own).await,
        200,
        "an owner's pipeline key, its own run"
    );

    let first = pipeline_key(&rig, &bob, &mut bob_pk, 1).await;
    let second = pipeline_key(&rig, &bob, &mut bob_pk, 2).await;
    let plain = key_for(&rig, &bob, &mut bob_pk, 1, true).await;
    let run = pipeline_key_run(&rig, &first).await;
    for (who, client, want) in [
        ("the key that started it", &first, 200),
        ("another key of the same pipeline", &second, 403),
        ("the account", &bob, 200),
        ("the account's plain key", &plain, 200),
    ] {
        assert_eq!(receipt_status(client, &rig.app, &run).await, want, "{who}");
    }
    // The export route takes `*`, which no pipeline key has.
    for (who, client, want) in [
        ("the key that started it", &first, 403),
        ("the account", &bob, 200),
        ("the account's plain key", &plain, 200),
    ] {
        let (status, answer) = export_run(client, &rig.app, &run).await;
        assert_eq!(status, want, "{who}: {answer}");
    }
}

/// The status a receipt of `run` answers `client`.
async fn receipt_status(client: &Client, app: &str, run: &str) -> u16 {
    match client.pipeline_receipt(app, run).await {
        Ok(_) => 200,
        Err(calimero_client::Error::Api { status, .. }) => status,
        Err(e) => panic!("not an answer: {e}"),
    }
}

/// A pipeline key of `owner` for the app's `chain`, on node `node`.
async fn pipeline_key(
    rig: &Rig,
    owner: &Client,
    pk: &mut SoftAuthenticator,
    node: usize,
) -> Client {
    let body = json!({ "apps": [rig.app], "pipelines": ["chain"], "methods": ["__blob"] });
    let req = Request::new(Method::POST, "auth/apikeys").json(body);
    let made = owner.transport().confirmed(req, pk).await.unwrap();
    let client = rig.c.client(node);
    client.use_api_key(made["key"].as_str().unwrap()).await;
    client
}

/// A run of `chain` that the pipeline key `key` started over a file it uploaded, once it ended.
async fn pipeline_key_run(rig: &Rig, key: &Client) -> String {
    let doc = key.upload_bytes(&rig.app, vec![7u8; 4096]).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({ "inputs": { "docs": [doc] }, "maxCost": AMPLE_COST.to_string() });
    let started = key.start_pipeline_run_with(&rig.app, "chain", body).await;
    let run = started.unwrap()["run"].as_str().unwrap().to_owned();
    let _done = rig.ended(&run).await;
    run
}
