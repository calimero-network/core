//! A pipeline run fed through `POST /apps/{app}/pipelines/{name}/inputs` and taken out through
//! `POST /apps/{app}/export/{ref}`: the final steps' outputs leave, every other file the run read
//! or made stays held. The steps run the `compute` fixture's component, as the package's own or as
//! a module another package publishes.

use std::time::Duration;

use calimero_client::{Client, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::node::ComputeLimits;
use common::{
    mpk_parts, mpk_with_pipelines, signed_up, typed, Cluster, ExportFile as _, JobNode, PUBLISHER,
};
use reqwest::Method;
use serde_json::{json, Value};

use crate::common;

const JOB: u64 = 4; // the job node's id
const WAIT: Duration = Duration::from_secs(180); // a run of the chain ends well within it
const OVER_PART: usize = 16 * 1024 * 1024 + 1; // one byte past the 16 MiB a body may carry

const MODULE: &str = "com.test.module@1.0.0"; // the module package a recipe's steps name
const CHAIN: &str = "apiVersion: compute.calimero.network/v1
kind: Pipeline
name: chain
inputs:
  docs: { kind: files }
steps:
  a: { method: digest, inputs: [inputs.docs] }
  b: { method: digest, inputs: [a.outputs] }
outputs: [b.outputs]
";

struct Rig {
    c: Cluster,
    alice: Client,
    pk: SoftAuthenticator,
    app: String,
    _job: JobNode,
}

impl Rig {
    /// `modules`: the pipeline is a package of pipelines alone, its steps in another package's module.
    async fn start(modules: bool) -> Self {
        let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
        for n in c.nodes.iter().flatten() {
            n.node.set_compute_limits(ComputeLimits {
                poll: Duration::from_millis(200),
                ..ComputeLimits::default()
            });
        }
        let (alice, pk) = signed_up(&c, 0, "alice").await;
        let _org = alice.orgs().create("alice org", None, None).await.unwrap();
        let compute = common::components("fixture-compute")
            .compute
            .expect("a compute component");
        let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
        let (own, chain) = if modules {
            let module = mpk_parts(
                "com.test.module",
                "1.0.0",
                None,
                Some(&compute),
                "0.1.0",
                &key,
            );
            let _installed = alice.packages().upload(module, None).await.unwrap();
            (
                None,
                CHAIN.replace("method:", &format!("module: {MODULE}, method:")),
            )
        } else {
            (Some(compute.as_slice()), CHAIN.to_owned())
        };
        let mpk = mpk_with_pipelines(
            "com.test.job",
            "1.0.0",
            None,
            own,
            &[("pipelines/chain.yaml", &chain)],
            &key,
        );
        let _installed = alice.packages().upload(mpk, None).await.unwrap();
        let app = alice
            .apps()
            .create(typed(
                json!({ "name": "job", "package": "com.test.job", "version": "1.0.0" }),
            ))
            .await
            .unwrap()
            .app_id;
        let job = c.start_job_node(JOB, |_| {}).await;
        c.register_job_node(JOB, &job.url).await;
        Self {
            c,
            alice,
            pk,
            app,
            _job: job,
        }
    }

    async fn ended(&self, run: &str) -> Value {
        crate::harness::poll::eventually(WAIT, &format!("pipeline run {run} ended"), || async {
            let v = self.alice.pipeline_run(&self.app, run).await.unwrap();
            if v["state"] == "running" {
                Err(v)
            } else {
                Ok(v)
            }
        })
        .await
    }
}

fn output_ids(v: &Value, step: &str) -> Vec<String> {
    v["steps"][step]["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_owned())
        .collect()
}

fn refusal(e: &calimero_client::Error) -> (u16, String) {
    match e {
        calimero_client::Error::Api { status, code, .. } => (*status, code.clone()),
        other => panic!("not a refusal: {other}"),
    }
}

/// An input sent as bytes runs; the final step's output exports, the input and step `a`'s
/// output (neither named by `outputs`) do not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_input_sent_as_bytes_runs_and_only_final_outputs_export() {
    runs_and_only_final_outputs_export(Rig::start(false).await).await;
}

/// The same run of a pipeline built only from another package's module.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pipeline_built_from_a_module_runs_and_only_final_outputs_export() {
    runs_and_only_final_outputs_export(Rig::start(true).await).await;
}

async fn runs_and_only_final_outputs_export(rig: Rig) {
    let input = rig
        .alice
        .apps()
        .pipelines_add_input(&rig.app, "chain", b"one input".to_vec())
        .await
        .unwrap();
    assert_eq!(input.size, 9);
    let req = Request::new(
        Method::POST,
        format!("apps/{}/pipelines/chain/runs", rig.app),
    )
    .json(json!({ "inputs": { "docs": [input.id] } }));
    let started: Value = rig
        .alice
        .transport()
        .send(req)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run = started["run"].as_str().expect("a run id").to_owned();
    let done = rig.ended(&run).await;
    assert_eq!(done["state"], "succeeded", "{done}");

    let finals = output_ids(&done, "b");
    assert!(!finals.is_empty(), "{done}");
    for id in &finals {
        let bytes = rig.alice.export_file(&rig.app, id).await.unwrap();
        assert!(!bytes.is_empty(), "final output {id} exports its bytes");
    }
    for id in output_ids(&done, "a").iter().chain([&input.id]) {
        let e = rig.alice.export_file(&rig.app, id).await.unwrap_err();
        assert_eq!(refusal(&e).0, 404, "held file {id} leaves: {e}");
    }
    drop(rig.c);
}

/// The input route refuses a pipeline the release does not register, a body past 16 MiB, an API
/// key scoped to another pipeline, and a signed-in account outside the app's organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_input_is_refused_for_no_pipeline_too_large_another_pipelines_key_or_an_outsider() {
    let mut rig = Rig::start(false).await;
    let req = Request::new(Method::POST, "auth/apikeys")
        .json(json!({ "apps": [rig.app], "pipelines": ["other"] }));
    let made = rig
        .alice
        .transport()
        .confirmed(req, &mut rig.pk)
        .await
        .unwrap();
    let key = rig.c.client(1);
    key.use_api_key(made["key"].as_str().unwrap()).await;
    let e = key
        .apps()
        .pipelines_add_input(&rig.app, "chain", b"x".to_vec())
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), (403, "FORBIDDEN".to_owned()), "{e}");
    let apps = rig.alice.apps();
    let e = apps
        .pipelines_add_input(&rig.app, "nope", b"x".to_vec())
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), (404, "NO_SUCH_PIPELINE".to_owned()), "{e}");
    let e = apps
        .pipelines_add_input(&rig.app, "chain", vec![0; OVER_PART])
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), (413, "TOO_LARGE".to_owned()), "{e}");
    let (bob, _pk) = signed_up(&rig.c, 1, "bob").await;
    let e = bob
        .apps()
        .pipelines_add_input(&rig.app, "chain", b"x".to_vec())
        .await
        .unwrap_err();
    assert!(
        matches!(refusal(&e).0, 403 | 404),
        "an outsider adds an input: {e}"
    );
}
