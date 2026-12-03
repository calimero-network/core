//! Starting a run: the release's checked definition, bound inputs and params, an idempotency
//! key, then the group and its first waves in the same call.

use std::collections::BTreeMap;

use calimero_pipeline::{
    check, check_inputs, check_params, from_canonical, Env, Pipeline, SpecError,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::host::{Host, Units};
use crate::machine::NewRun;
use crate::wave::SELF_MODULE;
use crate::{PipelineError, Pipelines};

pub const MAX_ACTIVE_PIPELINE_RUNS: usize = 8; // runs going at once per app
pub const MAX_IDEMPOTENCY_KEY_BYTES: usize = 256; // a CI job or request id fits; only its hash is kept
const MAX_PIPELINE_NAME_BYTES: usize = 64; // the language's bound on a pipeline's name
const PIPELINES_DIR: &str = "pipelines"; // where a release keeps each pipeline's canonical JSON

/// A start as a caller asks for it; the caller itself comes from the call, never from here.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartRequest {
    pub pipeline: String,
    pub inputs: BTreeMap<String, Vec<String>>,
    pub params: BTreeMap<String, Value>,
    pub max_usage: Option<Units>,
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunStarted {
    pub run: String,
}

/// The run a caller's idempotency key started, and the request it started it with.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyRow {
    pub run: String,
    pub request: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// What an idempotency key's request is compared by: every field but the key itself.
fn request_hash(req: &StartRequest) -> String {
    let usage = req.max_usage.map(|u| json!([u.fuel, u.wall_ms]));
    let request = json!([req.pipeline, req.inputs, req.params, usage]);
    sha256_hex(request.to_string().as_bytes())
}

fn spec_error(e: &SpecError) -> PipelineError {
    PipelineError::new(e.code, format!("{}: {}", e.path, e.message))
}

/// A pipeline's name as the language allows it, so it never reaches outside the release's folder.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PIPELINE_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Pipelines {
    /// The release's definition of `name`: parsed, in canonical form, and its hash.
    pub(crate) fn definition(
        &self,
        host: &impl Host,
        name: &str,
    ) -> Result<(Pipeline, String, String), PipelineError> {
        let missing = || {
            PipelineError::new(
                "NO_SUCH_PIPELINE",
                format!("the release has no pipeline `{name}`"),
            )
        };
        if !valid_name(name) {
            return Err(missing());
        }
        let bytes = host
            .release_file(&format!("{PIPELINES_DIR}/{name}.json"))
            .ok_or_else(missing)?;
        let bad = |why: String| PipelineError::new("BAD_PIPELINE", why);
        let pipeline = from_canonical(&bytes)
            .map_err(|errs| bad(errs.first().map_or_else(String::new, ToString::to_string)))?;
        if pipeline.name != name {
            let why = format!("the file of `{name}` defines `{}`", pipeline.name);
            return Err(bad(why));
        }
        let canonical = calimero_pipeline::canonical_json(&pipeline);
        let hash = sha256_hex(&canonical);
        let json = String::from_utf8(canonical).map_err(|_| bad("not UTF-8".into()))?;
        Ok((pipeline, json, hash))
    }

    /// What the node offers a definition: the release's own methods, each pinned module's, and
    /// the pools.
    pub(crate) fn env(&self, host: &impl Host, p: &Pipeline) -> Env {
        let mut modules = BTreeMap::new();
        let _own = modules.insert(
            SELF_MODULE.to_owned(),
            host.methods(None).unwrap_or_default(),
        );
        let named = p
            .steps
            .values()
            .filter_map(|s| s.module.as_ref())
            .chain(&p.module);
        for module in named.filter(|m| *m != SELF_MODULE) {
            if let Some(methods) = host.methods(Some(module)) {
                let _prev = modules.insert(module.clone(), methods);
            }
        }
        Env {
            default_module: Some(SELF_MODULE.to_owned()),
            modules,
            pools: host.pools(),
        }
    }

    /// The definition checked against what the node offers: modules, methods, limits, pools.
    fn checked(&self, host: &impl Host, p: &Pipeline) -> Result<(), PipelineError> {
        check(p, &self.env(host, p)).map_err(|errs| {
            errs.first()
                .map_or_else(|| PipelineError::new("BAD_PIPELINE", ""), spec_error)
        })
    }

    /// Starts a run of the release's pipeline `req.pipeline` for `caller`.
    pub fn start(
        &self,
        host: &mut impl Host,
        caller: &str,
        req: &StartRequest,
    ) -> Result<RunStarted, PipelineError> {
        let meta = self.meta(host)?;
        self.writable(&meta)?;
        let key = match req.idempotency_key.as_deref() {
            Some(k) if k.is_empty() || k.len() > MAX_IDEMPOTENCY_KEY_BYTES => {
                let why = format!("an idempotency key is 1 to {MAX_IDEMPOTENCY_KEY_BYTES} bytes");
                return Err(PipelineError::new("BAD_IDEMPOTENCY_KEY", why));
            }
            Some(k) => Some(sha256_hex(format!("{caller}\n{k}").as_bytes())),
            None => None,
        };
        let (pipeline, json, hash) = self.definition(host, &req.pipeline)?;
        self.checked(host, &pipeline)?;
        let inputs = check_inputs(&pipeline, &req.inputs).map_err(|e| spec_error(&e))?;
        let params = check_params(&pipeline, &req.params).map_err(|e| spec_error(&e))?;
        let request = request_hash(req);
        if let Some(key) = &key {
            if let Some(row) = self.key_row(host, key)? {
                if row.request != request {
                    let why = "this idempotency key started a different pipeline run";
                    return Err(PipelineError::new("IDEMPOTENCY_KEY_REUSED", why));
                }
                return Ok(RunStarted { run: row.run });
            }
        }
        if meta.active.len() >= MAX_ACTIVE_PIPELINE_RUNS {
            let why = "this app has too many pipeline runs going; wait for one to end";
            return Err(PipelineError::new("TOO_MANY_PIPELINE_RUNS", why));
        }
        let secret_params = pipeline
            .params
            .iter()
            .filter(|(_, p)| p.secret)
            .map(|(name, _)| name.clone())
            .collect();
        let run = self.open(
            host,
            NewRun {
                pipeline,
                hash,
                json,
                inputs,
                params,
                caller: caller.to_owned(),
                max_usage: req.max_usage,
                limits: BTreeMap::new(),
                retry_of: None,
                key: key.clone(),
                secret_params,
            },
        )?;
        if let Some(key) = key {
            let row = KeyRow {
                run: run.clone(),
                request,
            };
            self.put_key_row(host, &key, &row)?;
        }
        Ok(RunStarted { run })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use calimero_pipeline::compile;

    use super::*;
    use crate::host::Refusal;
    use crate::rows::{RunState, StepStatus};
    use crate::testkit::Sim;

    const SRC: &str = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: docs\ninputs:\n  files: { kind: files, maxItems: 10 }\nparams:\n  lang: { type: string, default: en }\n  token: { type: string, secret: true }\nsteps:\n  each: { method: m, forEach: inputs.files, maxItems: 10 }\n";

    fn req(files: usize) -> StartRequest {
        StartRequest {
            pipeline: "docs".into(),
            inputs: BTreeMap::from([(
                "files".to_owned(),
                (0..files).map(|i| format!("f{i}")).collect(),
            )]),
            params: BTreeMap::from([("token".to_owned(), json!("s3cret"))]),
            ..StartRequest::default()
        }
    }

    fn keyed(files: usize, key: &str) -> StartRequest {
        StartRequest {
            idempotency_key: Some(key.into()),
            ..req(files)
        }
    }

    #[test]
    fn a_start_opens_a_run_of_the_releases_pipeline() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let run = sim.launch("alice", &req(2)).unwrap().run;
        let head = sim.head(&run);
        let canonical = calimero_pipeline::canonical_json(&compile(SRC).unwrap());
        assert_eq!(
            (head.pipeline.as_str(), head.caller.as_str()),
            ("docs", "alice")
        );
        assert_eq!(head.hash, sha256_hex(&canonical));
        assert_eq!(head.secret_params, ["token".to_owned()].into());
        assert_eq!(sim.step(&run, "each").started, 2);
        assert_eq!(sim.host.groups[&run].policy.definition, head.hash);
        let params = sim.lib.params(&sim.host, &run).unwrap();
        assert_eq!(params["lang"], r#""en""#);
    }

    #[test]
    fn a_release_file_is_hashed_in_its_canonical_form() {
        let mut sim = Sim::new();
        let canonical = calimero_pipeline::canonical_json(&compile(SRC).unwrap());
        let value: Value = serde_json::from_slice(&canonical).unwrap();
        let pretty = serde_json::to_vec_pretty(&value).unwrap();
        let _prev = sim.host.files.insert("pipelines/docs.json".into(), pretty);
        let run = sim.launch("alice", &req(1)).unwrap().run;
        assert_eq!(sim.head(&run).hash, sha256_hex(&canonical));
    }

    #[test]
    fn a_release_file_that_is_not_its_pipelines_json_is_refused() {
        let mut sim = Sim::new();
        let yaml = SRC.as_bytes().to_vec();
        let _prev = sim.host.files.insert("pipelines/docs.json".into(), yaml);
        assert_eq!(
            sim.launch("alice", &req(1)).unwrap_err().code,
            "BAD_PIPELINE"
        );
        sim.publish(&SRC.replace("name: docs", "name: other"));
        let other = sim.host.files.remove("pipelines/other.json").unwrap();
        let _prev = sim.host.files.insert("pipelines/docs.json".into(), other);
        assert_eq!(
            sim.launch("alice", &req(1)).unwrap_err().code,
            "BAD_PIPELINE"
        );
    }

    #[test]
    fn a_pipeline_the_release_lacks_or_cannot_name_is_refused() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let docs = sim.host.files["pipelines/docs.json"].clone();
        for path in ["pipelines/../docs.json", "pipelines/a/b.json"] {
            let _prev = sim.host.files.insert(path.into(), docs.clone());
        }
        for name in ["nope", "../docs", "a/b", "", &"x".repeat(65)] {
            let r = StartRequest {
                pipeline: name.into(),
                ..req(1)
            };
            assert_eq!(
                sim.launch("alice", &r).unwrap_err().code,
                "NO_SUCH_PIPELINE",
                "{name}"
            );
        }
        let _prev = sim
            .host
            .files
            .insert("pipelines/bad.json".into(), b"{".to_vec());
        let r = StartRequest {
            pipeline: "bad".into(),
            ..req(1)
        };
        assert_eq!(sim.launch("alice", &r).unwrap_err().code, "BAD_PIPELINE");
        assert!(sim.host.groups.is_empty());
    }

    #[test]
    fn a_definition_the_node_cannot_run_is_refused_before_any_group() {
        let mut sim = Sim::new();
        sim.publish(&SRC.replace("method: m", "method: nope"));
        assert_eq!(
            sim.launch("alice", &req(1)).unwrap_err().code,
            "UNKNOWN_METHOD"
        );
        sim.publish(&SRC.replace("method: m", "method: m, module: com.acme.x"));
        assert_eq!(
            sim.launch("alice", &req(1)).unwrap_err().code,
            "UNKNOWN_MODULE"
        );
        let _prev = sim.host.pools.insert("small".into(), 1);
        sim.publish(&SRC.replace("method: m", "method: m, pool: small"));
        assert_eq!(
            sim.launch("alice", &req(1)).unwrap_err().code,
            "POOL_MEMORY"
        );
        assert!(sim.host.groups.is_empty());
    }

    #[test]
    fn a_module_the_release_pins_is_checked_with_its_methods() {
        let mut sim = Sim::new();
        let caps = sim.host.methods[&None].clone();
        let _prev = sim.host.methods.insert(Some("com.acme.x".into()), caps);
        sim.publish(&SRC.replace("method: m", "method: m, module: com.acme.x"));
        let run = sim.launch("alice", &req(1)).unwrap().run;
        assert_eq!(sim.host.groups[&run].policy.modules, ["com.acme.x"]);
    }

    #[test]
    fn inputs_and_params_bind_within_their_declarations() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        assert_eq!(
            sim.launch("alice", &req(11)).unwrap_err().code,
            "BAD_INPUTS"
        );
        assert_eq!(sim.launch("alice", &req(0)).unwrap_err().code, "BAD_INPUTS");
        let mut r = req(1);
        let _prev = r.params.insert("lang".into(), json!(3));
        assert_eq!(sim.launch("alice", &r).unwrap_err().code, "BAD_PARAMS");
        assert!(sim.host.groups.is_empty());
    }

    #[test]
    fn an_idempotency_key_answers_its_run_again_for_the_same_request_only() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let first = sim.launch("alice", &keyed(1, "job-7")).unwrap();
        assert_eq!(sim.launch("alice", &keyed(1, "job-7")).unwrap(), first);
        assert_eq!(sim.host.groups.len(), 1);
        let reused = sim.launch("alice", &keyed(2, "job-7")).unwrap_err();
        assert_eq!(reused.code, "IDEMPOTENCY_KEY_REUSED");
        let other = sim.launch("bob", &keyed(1, "job-7")).unwrap();
        assert_ne!(other, first);
        for bad in ["", &"k".repeat(MAX_IDEMPOTENCY_KEY_BYTES + 1)] {
            let code = sim.launch("alice", &keyed(1, bad)).unwrap_err().code;
            assert_eq!(code, "BAD_IDEMPOTENCY_KEY");
        }
    }

    #[test]
    fn a_key_is_forgotten_with_its_run_record() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let first = sim.launch("alice", &keyed(1, "job-7")).unwrap().run;
        sim.finish_all(&first);
        for _ in 0..crate::FINISHED_PIPELINE_RUNS_KEPT {
            let run = sim.launch("alice", &req(1)).unwrap().run;
            sim.finish_all(&run);
        }
        let again = sim.launch("alice", &keyed(1, "job-7")).unwrap().run;
        assert_ne!(again, first);
    }

    #[test]
    fn at_most_eight_runs_go_at_once() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let runs: Vec<_> = (0..MAX_ACTIVE_PIPELINE_RUNS)
            .map(|_| sim.launch("alice", &req(1)).unwrap().run)
            .collect();
        let refused = sim.launch("alice", &req(1)).unwrap_err();
        assert_eq!(refused.code, "TOO_MANY_PIPELINE_RUNS");
        sim.finish_all(&runs[0]);
        assert_eq!(sim.head(&runs[0]).state, RunState::Succeeded);
        assert!(sim.launch("alice", &req(1)).is_ok());
    }

    #[test]
    fn a_group_the_node_refuses_leaves_nothing_behind() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        sim.host.refuse_group = Some(Refusal::Other("MAX_USAGE_REQUIRED".into()));
        let rows = sim.host.rows.clone();
        let refused = sim.launch("alice", &keyed(1, "k")).unwrap_err();
        assert_eq!(refused.code, "MAX_USAGE_REQUIRED");
        assert_eq!(sim.host.rows, rows);
    }

    #[test]
    fn a_budget_goes_to_the_group_and_the_head() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let budget = Units {
            fuel: 5_000,
            wall_ms: 60_000,
        };
        let r = StartRequest {
            max_usage: Some(budget),
            ..req(1)
        };
        let run = sim.launch("alice", &r).unwrap().run;
        assert_eq!(sim.host.groups[&run].policy.max_usage, Some(budget));
        assert_eq!(sim.head(&run).max_usage, Some(budget));
        assert_eq!(sim.step(&run, "each").status, StepStatus::Running);
    }

    #[test]
    fn a_start_past_the_runs_write_limit_leaves_nothing_behind() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        sim.host.writes_left = Some(3);
        let rows = sim.host.rows.clone();
        assert_eq!(sim.launch("alice", &req(1)).unwrap_err().code, "RUN_LIMIT");
        assert_eq!(sim.host.rows, rows);
        sim.host.writes_left = None;
        assert!(sim.launch("alice", &req(1)).is_ok());
    }

    #[test]
    fn an_older_library_refuses_to_start() {
        let mut sim = Sim::new();
        sim.publish(SRC);
        let newer = Pipelines::with_format("p", crate::rows::FORMAT + 1);
        let mut meta = newer.meta(&sim.host).unwrap();
        newer.put_meta(&mut sim.host, &mut meta).unwrap();
        assert_eq!(
            sim.launch("alice", &req(1)).unwrap_err().code,
            "UNSUPPORTED_FORMAT"
        );
    }

    #[test]
    fn a_request_hash_covers_every_field_but_the_key() {
        let base = keyed(1, "a");
        let hash = request_hash(&base);
        assert_eq!(request_hash(&keyed(1, "b")), hash);
        let mut changed = vec![req(2)];
        let mut r = base.clone();
        r.pipeline = "other".into();
        changed.push(r);
        let mut r = base.clone();
        let _prev = r.params.insert("lang".into(), json!("fr"));
        changed.push(r);
        let mut r = base.clone();
        r.max_usage = Some(Units {
            fuel: 1,
            wall_ms: 1,
        });
        changed.push(r);
        for r in changed {
            assert_ne!(request_hash(&r), hash);
        }
    }
}
