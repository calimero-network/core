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

mod apps;
mod backups;
mod caching;
mod events;
mod exports;
mod fan_out;
mod pipeline_keys;
mod receipts;
mod registry_modules;
mod retention;
mod retries;
mod runs;
mod starts;
mod usage_budget;
mod validation;

const JOB_A: u64 = 4;

const JOB_B: u64 = 5;

const WAIT: Duration = Duration::from_secs(180);

const QUEUED_TIMEOUT: Duration = Duration::from_secs(3); // far below the 10 minutes a node waits

const INPUT_LEN: usize = 3 * 1024 * 1024 + 512 * 1024; // 3.5 MiB

const AMPLE_FUEL: u64 = 1_000_000_000_000_000; // a budget no test run reaches

const AMPLE_WALL_MS: u64 = 1_000_000_000_000; // likewise

const CHECK_FUEL: u64 = 20_000_000_000; // the fuel cap of the fixture's `check` method

const BURN_FUEL: u64 = 1_000_000; // the fuel cap of the fixture's `burn` method

const SPIN_WALL_SECS: u64 = 2; // the wall cap of the fixture's `spin` method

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
outputs: [each.outputs]
";

const BURNT: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: burnt
inputs:
  docs: { kind: files }
steps:
  each: { method: burn, forEach: inputs.docs, maxItems: 20, allowFailures: 20 }
";

const SPUN: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: spun
inputs:
  docs: { kind: files }
steps:
  each: { method: spin, forEach: inputs.docs, maxItems: 20, allowFailures: 20 }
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

const DEFAULT_PIPELINES: [(&str, &str); 16] = [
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

    /// A rig whose app registers only the pipelines the budget tests run (a bundle holds at most
    /// 16 pipelines, and the default set is full).
    async fn start_budgeted(job_ids: &[u64]) -> Self {
        let set = [
            ("pipelines/burnt.yaml", BURNT),
            ("pipelines/spun.yaml", SPUN),
            ("pipelines/costed.yaml", COSTED),
        ];
        Self::start_set(job_ids, false, &set, |_| {}).await
    }

    async fn start_with(job_ids: &[u64], configure: impl Fn(&mut calimero_node::Config)) -> Self {
        Self::start_full(job_ids, false, configure).await
    }

    async fn start_full(
        job_ids: &[u64],
        with_app_code: bool,
        configure: impl Fn(&mut calimero_node::Config),
    ) -> Self {
        Self::start_set(job_ids, with_app_code, &DEFAULT_PIPELINES, configure).await
    }

    /// [`Rig::start_with`]; `with_app_code` also ships the fixture app, whose methods publish a
    /// run's output and grant a download.
    async fn start_set(
        job_ids: &[u64],
        with_app_code: bool,
        pipelines: &[(&str, &str)],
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
        let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
        let _installed = alice
            .packages()
            .upload(
                mpk_with_pipelines(
                    "com.test.job",
                    "1.0.0",
                    wasm.as_deref(),
                    Some(&compute),
                    pipelines,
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
            "maxUsage": ample_usage()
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

/// The status and code of a refusal.
fn refused<T: std::fmt::Debug>(r: Result<T, calimero_client::Error>) -> (u16, String) {
    match r {
        Err(calimero_client::Error::Api { status, code, .. }) => (status, code),
        other => panic!("not refused: {other:?}"),
    }
}

fn step_run(v: &Value, step: &str) -> String {
    let runs = v["steps"][step]["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "step {step} has exactly one run: {v}");
    runs[0].as_str().unwrap().to_owned()
}

/// A second member of the app's organization, signed up on node `node`.
async fn member(rig: &mut Rig, node: usize, name: &str) -> Client {
    let org = wire(rig.alice.apps().get(&rig.app).await.unwrap())["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let (member, _pk) = signed_up(&rig.c, node, name).await;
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
    member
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

fn cached(v: &Value, step: &str) -> bool {
    v["steps"][step]["cached"] == json!(true)
}

fn ample_usage() -> Value {
    max_usage(AMPLE_FUEL, AMPLE_WALL_MS)
}

/// `maxUsage` as a request carries it: decimal strings.
fn max_usage(fuel: u64, wall_ms: u64) -> Value {
    json!({ "fuel": fuel.to_string(), "wallMs": wall_ms.to_string() })
}

/// What a request body bound to a budget needs to be a start of `pipeline` over `files`.
fn budgeted(files: &[String], usage: &Value) -> Value {
    json!({ "inputs": { "docs": files }, "maxUsage": usage })
}

/// `client`'s start of `pipeline` with `body`, as the route takes it: the answer.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn start_budgeted(
    client: &Client,
    rig: &Rig,
    pipeline: &str,
    body: Value,
) -> Result<Value, calimero_client::Error> {
    let path = format!("apps/{}/pipelines/{pipeline}/runs", rig.app);
    client
        .transport()
        .json(Request::new(Method::POST, path).json(body))
        .await
}

async fn files_for(rig: &Rig, n: usize) -> Vec<String> {
    let mut files = Vec::new();
    for i in 0..n {
        files.push(rig.upload(format!("document {i}").as_bytes()).await);
    }
    files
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
