//! `meroctl pipeline`: start, read and cancel the pipeline runs of an app instance. A pipeline
//! is registered by the release the instance runs (`meroctl package pipelines`); its inputs are the
//! instance's sealed files (`meroctl file upload`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use calimero_client::pipeline_events::PipelineEvent;
use calimero_client::receipt::{PipelineReceipt, RunEntry};
use clap::Subcommand;
use eyre::{bail, eyre, WrapErr};
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::env::{to_json, DevPasskey, Env};

const WAIT_POLL: Duration = Duration::from_secs(1);

#[derive(Debug, Subcommand)]
pub enum PipelineCmd {
    /// Ship a pipeline file as a release of its package: check it, pack it with the package's
    /// components into a signed `.mpk` and install it (`app release --pipeline FILE`'s flags).
    /// Prints the release and the pipelines the cluster registered, each with the modules it pins.
    Apply {
        file: PathBuf,
        #[command(flatten)]
        release: Box<crate::make::ReleaseArgs>,
    },
    /// Check a pipeline file and print every problem with its path; exit 1 when it is not valid.
    /// With `--package` and `--version`, check it as that release would install it.
    Validate {
        file: PathBuf,
        #[arg(long, requires = "version")]
        package: Option<String>,
        #[arg(long, requires = "package")]
        version: Option<String>,
    },
    /// What a run of the pipeline `name` would take: runs, fuel and cost per step. Starts nothing.
    Estimate {
        app: String,
        name: String,
        /// Count the files bound to an input: `NAME=ID[,ID...]`; once per input.
        #[arg(
            long = "input",
            value_name = "NAME=ID[,ID...]",
            conflicts_with = "counts"
        )]
        inputs: Vec<String>,
        /// Give an input's file count directly: `NAME=N`; once per input.
        #[arg(long = "count", value_name = "NAME=N")]
        counts: Vec<String>,
    },
    /// Start a run of the pipeline `name`; prints `{ run }`, or with `--wait` the ended run.
    Run {
        /// The app instance (alias or id).
        app: String,
        name: String,
        /// Bind an input to file ids: `NAME=ID[,ID...]`; once per input.
        #[arg(long = "input", value_name = "NAME=ID[,ID...]")]
        inputs: Vec<String>,
        /// Give a param: `NAME=VALUE` (a number or boolean as such, else text); once per param.
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Give the run a budget of fuel: all its jobs together may use this much, each job is
        /// granted what is left. Needs `--max-wall-ms`.
        #[arg(long, value_name = "FUEL", requires = "max_wall_ms")]
        max_fuel: Option<String>,
        /// Give the run a budget of wall time, in milliseconds summed over its jobs (not the
        /// clock's). Needs `--max-fuel`.
        #[arg(long, value_name = "MS", requires = "max_fuel")]
        max_wall_ms: Option<String>,
        /// Make a repeat of this command the same run: a CI job passes its job id, say. Without
        /// one the client still makes a key for its own retries.
        #[arg(long, value_name = "KEY")]
        idempotency_key: Option<String>,
        /// Wait until the run is no longer running and print it.
        #[arg(long)]
        wait: bool,
    },
    /// Start a new run of an ended run's pipeline, release, inputs and params with some limits
    /// raised; steps that already succeeded are answered from the step cache.
    Retry {
        app: String,
        run: String,
        /// Raise a step's limit: `STEP.fuel=N`, `STEP.memoryMib=N` or `STEP.wallSecs=N`; repeatable.
        #[arg(long = "limit", value_name = "STEP.FIELD=N")]
        limits: Vec<String>,
        /// Give the run a budget of fuel: all its jobs together may use this much, each job is
        /// granted what is left. Needs `--max-wall-ms`.
        #[arg(long, value_name = "FUEL", requires = "max_wall_ms")]
        max_fuel: Option<String>,
        /// Give the run a budget of wall time, in milliseconds summed over its jobs (not the
        /// clock's). Needs `--max-fuel`.
        #[arg(long, value_name = "MS", requires = "max_fuel")]
        max_wall_ms: Option<String>,
        /// Make a repeat of this command the same run: a CI job passes its job id, say. Without
        /// one the client still makes a key for its own retries.
        #[arg(long, value_name = "KEY")]
        idempotency_key: Option<String>,
        /// Wait until the new run is no longer running and print it.
        #[arg(long)]
        wait: bool,
    },
    /// One run: its state and each step's status, runs, outputs, reason, cost and what the step cache answered.
    Get { app: String, run: String },
    /// Cancel a run: its pending steps end cancelled and its running steps' runs stop.
    Cancel { app: String, run: String },
    /// Follow a run live: one JSON line per event (`snapshot`, `run`, `step`), then the `end` event
    /// as the answer; exits when the run is no longer running.
    Watch { app: String, run: String },
    /// The instance's recent runs, newest first.
    Runs { app: String },
    /// Show how many days the app keeps its pipeline results, or with `--result-days` set it
    /// (1 to 90, 7 until set). An app's owner or whoever manages its organization's apps.
    Settings {
        app: String,
        #[arg(long, value_name = "DAYS")]
        result_days: Option<u32>,
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    /// The signed receipt of an ended run; with `--verify`, also check its signature under the
    /// answering node's attested key and every output's hash against the downloaded file.
    Receipt {
        app: String,
        run: String,
        #[arg(long)]
        verify: bool,
        /// Write the receipt answer here.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Print the module log of one compute run of a step (stdout, stderr and `log` lines) to
    /// stdout, where an earlier release kept one: a current cluster keeps none.
    Logs {
        app: String,
        run: String,
        #[arg(long)]
        step: String,
        /// The run's place among the step's runs, which is its item's place.
        #[arg(long, default_value_t = 0)]
        index: usize,
    },
    /// Download the files of an ended run that may leave it (its final outputs), as `STEP-INDEX.bin`
    /// in `--out`.
    /// Each appears only after every check on it passed.
    Download {
        app: String,
        run: String,
        #[arg(long, default_value = ".")]
        out: PathBuf,
    },
}

/// The compute run that ran item `index` of `step` of pipeline run `run`.
fn step_run(view: &Value, step: &str, index: usize) -> eyre::Result<String> {
    view["steps"][step]["runs"][index]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| eyre!("step {step} has no run {index}"))
}

/// Exports every output of `run` that may leave the app (those of the steps its pipeline's
/// `outputs` names) into `out`; prints what it wrote.
async fn download_outputs(env: &Env, app: &str, run: &str, out: &Path) -> eyre::Result<Value> {
    let view = env.client.pipeline_run(app, run).await?;
    if view["state"] == "running" {
        bail!("the run is still running");
    }
    tokio::fs::create_dir_all(out).await?;
    let export = env.client.export_run(app, run).await?;
    let mut written = Vec::new();
    for (step, state) in view["steps"].as_object().into_iter().flatten() {
        for (i, output) in state["outputs"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let id = output["id"]
                .as_str()
                .ok_or_else(|| eyre!("an output of step {step} has no id"))?;
            if !export.holds(id) {
                continue;
            }
            let path = out.join(format!("{step}-{i}.bin"));
            written.push(crate::file::download_output(&export, id, &path).await?);
        }
    }
    Ok(json!({ "files": written, "missing": export.missing() }))
}

/// The `(step, file id, sha256)` of every output the receipt names.
fn receipt_outputs(receipt: &PipelineReceipt) -> Vec<(&str, &str, &str)> {
    receipt
        .steps
        .iter()
        .flat_map(|(step, s)| s.runs.iter().map(move |r| (step, r)))
        .flat_map(|(step, r)| {
            match r {
                RunEntry::Ran(p) => p.outputs.as_slice(),
                RunEntry::Cached(_) => &[],
            }
            .iter()
            .map(move |o| (step.as_str(), o.id.as_str(), o.sha256.as_str()))
        })
        .collect()
}

/// Fetches the receipt; with `verify`, checks the node's signature under its attested key and
/// each output file against the hash the receipt names.
async fn receipt(
    env: &Env,
    app: &str,
    run: &str,
    verify: bool,
    out: Option<&Path>,
) -> eyre::Result<Value> {
    let answer = env.client.pipeline_receipt(app, run).await?;
    let json = serde_json::to_value(&answer)?;
    if let Some(path) = out {
        tokio::fs::write(path, serde_json::to_vec_pretty(&json)?)
            .await
            .wrap_err_with(|| path.display().to_string())?;
    }
    if !verify {
        return Ok(json);
    }
    let receipt = env.client.verify_receipt(app, run, &answer).await?;
    let export = env.client.export_run(app, run).await?;
    let mut checked = Vec::new();
    for (step, id, sha256) in receipt_outputs(&receipt)
        .into_iter()
        .filter(|(_, id, _)| export.holds(id))
    {
        let done = export.file_to(id, &mut tokio::io::sink()).await?;
        checked
            .push(json!({ "step": step, "id": id, "matches": hex::encode(done.sha256) == sha256 }));
    }
    if checked.iter().any(|c| c["matches"] != true) {
        bail!("an output does not match its receipt: {}", json!(checked));
    }
    Ok(
        json!({ "verified": true, "node": answer.node, "outputs": checked, "missing": export.missing() }),
    )
}

fn split(arg: &str) -> eyre::Result<(&str, &str)> {
    arg.split_once('=')
        .filter(|(name, _)| !name.is_empty())
        .ok_or_else(|| eyre!("`{arg}` is not NAME=VALUE"))
}

/// `--input NAME=ID,ID` as the files bound to each input.
pub fn parse_inputs(args: &[String]) -> eyre::Result<Value> {
    let mut inputs: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for arg in args {
        let (name, ids) = split(arg)?;
        inputs
            .entry(name)
            .or_default()
            .extend(ids.split(',').filter(|id| !id.is_empty()));
    }
    Ok(json!(inputs))
}

/// `--param NAME=VALUE`, a value that reads as JSON (a number, a boolean) as that, else as text.
pub fn parse_params(args: &[String]) -> eyre::Result<Value> {
    let mut params = serde_json::Map::new();
    for arg in args {
        let (name, value) = split(arg)?;
        let value = serde_json::from_str(value)
            .ok()
            .filter(|v: &Value| v.is_number() || v.is_boolean())
            .unwrap_or_else(|| json!(value));
        if params.insert(name.to_owned(), value).is_some() {
            bail!("param `{name}` is given twice");
        }
    }
    Ok(Value::Object(params))
}

/// `--limit STEP.FIELD=N` as `{ STEP: { FIELD: N } }`; the node judges the field and the bounds.
fn parse_limits(args: &[String]) -> eyre::Result<Value> {
    let mut limits: BTreeMap<&str, serde_json::Map<String, Value>> = BTreeMap::new();
    for arg in args {
        let (path, value) = split(arg)?;
        let (step, field) = path
            .rsplit_once('.')
            .filter(|(step, field)| !step.is_empty() && !field.is_empty())
            .ok_or_else(|| eyre!("`{path}` is not STEP.FIELD"))?;
        let n: u64 = value
            .parse()
            .map_err(|_| eyre!("`{value}` is not a whole number"))?;
        if limits
            .entry(step)
            .or_default()
            .insert(field.to_owned(), json!(n))
            .is_some()
        {
            bail!("limit `{path}` is given twice");
        }
    }
    Ok(json!(limits))
}

/// Polls a started run until it is no longer running and returns it.
async fn wait_for(env: &Env, app: &str, started: &Value) -> eyre::Result<Value> {
    let id = started["run"]
        .as_str()
        .ok_or_else(|| eyre!("the node named no run"))?;
    loop {
        let run = env.client.pipeline_run(app, id).await?;
        if run["state"] != "running" {
            return Ok(run);
        }
        tokio::time::sleep(WAIT_POLL).await;
    }
}

/// Prints each event of the run as a line and returns the `end` event.
async fn watch(env: &Env, app: &str, run: &str) -> eyre::Result<Value> {
    let mut events = Box::pin(env.client.pipeline_run_events(app, run).await?);
    while let Some(e) = events.next().await {
        let line = json!({ "event": e.name(), "data": serde_json::from_str::<Value>(&e.data())? });
        if matches!(e, PipelineEvent::End(_)) {
            return Ok(line);
        }
        println!("{line}");
    }
    bail!("the stream closed before the run ended; run it again to reconnect")
}

/// `maxUsage` from the two flags, which clap takes only together.
fn max_usage(fuel: Option<&str>, wall_ms: Option<&str>) -> Option<Value> {
    fuel.zip(wall_ms)
        .map(|(fuel, wall_ms)| json!({ "fuel": fuel, "wallMs": wall_ms }))
}

/// The body of a start: the inputs, the params and the usage budget when one is given.
fn start_body(inputs: &[String], params: &[String], usage: Option<Value>) -> eyre::Result<Value> {
    let mut body = json!({ "inputs": parse_inputs(inputs)?, "params": parse_params(params)? });
    if let Some(usage) = usage {
        body["maxUsage"] = usage;
    }
    Ok(body)
}

/// `pipeline apply`: the file is checked on its own before anything is built, so a broken one
/// costs no build; the install then checks it against the release's modules and pools.
async fn apply(
    env: &Env,
    file: &Path,
    mut release: crate::make::ReleaseArgs,
) -> eyre::Result<Value> {
    let source = tokio::fs::read_to_string(file)
        .await
        .wrap_err_with(|| file.display().to_string())?;
    let checked = env
        .client
        .validate_pipeline(json!({ "source": source }))
        .await?;
    if checked["ok"] != true {
        println!("{}", serde_json::to_string_pretty(&checked)?);
        bail!("the pipeline is not valid");
    }
    release.pack.pipelines.push(file.to_owned());
    let mut shipped = crate::app::release(&release, env).await?;
    shipped["pipelines"] = env
        .client
        .package_pipelines(&release.package()?, &release.version)
        .await?;
    Ok(shipped)
}

/// `--count NAME=N` as `{ NAME: N }`.
fn parse_counts(args: &[String]) -> eyre::Result<Value> {
    let mut counts = serde_json::Map::new();
    for arg in args {
        let (name, n) = split(arg)?;
        let n: u32 = n
            .parse()
            .map_err(|_| eyre!("`{n}` is not a whole number"))?;
        if counts.insert(name.to_owned(), json!(n)).is_some() {
            bail!("count `{name}` is given twice");
        }
    }
    Ok(Value::Object(counts))
}

pub async fn run(cmd: PipelineCmd, env: &Env) -> eyre::Result<Value> {
    Ok(match cmd {
        PipelineCmd::Apply { file, release } => apply(env, &file, *release).await?,
        PipelineCmd::Validate {
            file,
            package,
            version,
        } => {
            let source = tokio::fs::read_to_string(&file)
                .await
                .wrap_err_with(|| file.display().to_string())?;
            let answer = env
                .client
                .validate_pipeline(
                    json!({ "source": source, "package": package, "version": version }),
                )
                .await?;
            if answer["ok"] != true {
                println!("{}", serde_json::to_string_pretty(&answer)?);
                bail!("the pipeline is not valid");
            }
            answer
        }
        PipelineCmd::Estimate {
            app,
            name,
            inputs,
            counts,
        } => {
            let body = if counts.is_empty() {
                json!({ "inputs": parse_inputs(&inputs)? })
            } else {
                json!({ "counts": parse_counts(&counts)? })
            };
            env.client
                .estimate_pipeline(&env.app(&app).await?, &name, body)
                .await?
        }
        PipelineCmd::Run {
            app,
            name,
            inputs,
            params,
            max_fuel,
            max_wall_ms,
            idempotency_key,
            wait,
        } => {
            let app = env.app(&app).await?;
            let usage = max_usage(max_fuel.as_deref(), max_wall_ms.as_deref());
            let mut body = start_body(&inputs, &params, usage)?;
            if let Some(key) = idempotency_key {
                body["idempotencyKey"] = json!(key);
            }
            let started = env
                .client
                .start_pipeline_run_with(&app, &name, body)
                .await?;
            if !wait {
                return Ok(started);
            }
            wait_for(env, &app, &started).await?
        }
        PipelineCmd::Retry {
            app,
            run,
            limits,
            max_fuel,
            max_wall_ms,
            idempotency_key,
            wait,
        } => {
            let app = env.app(&app).await?;
            let mut body = json!({ "limits": parse_limits(&limits)? });
            if let Some(usage) = max_usage(max_fuel.as_deref(), max_wall_ms.as_deref()) {
                body["maxUsage"] = usage;
            }
            if let Some(key) = idempotency_key {
                body["idempotencyKey"] = json!(key);
            }
            let started = env.client.retry_pipeline_run(&app, &run, body).await?;
            if !wait {
                return Ok(started);
            }
            wait_for(env, &app, &started).await?
        }
        PipelineCmd::Get { app, run } => {
            env.client.pipeline_run(&env.app(&app).await?, &run).await?
        }
        PipelineCmd::Cancel { app, run } => {
            env.client
                .cancel_pipeline_run(&env.app(&app).await?, &run)
                .await?
        }
        PipelineCmd::Watch { app, run } => watch(env, &env.app(&app).await?, &run).await?,
        PipelineCmd::Settings {
            app,
            result_days: None,
            ..
        } => to_json(
            &env.client
                .apps()
                .pipeline_settings(&env.app(&app).await?)
                .await?,
        )?,
        PipelineCmd::Settings {
            app,
            result_days: Some(days),
            dev_passkey,
        } => {
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = env
                .client
                .apps()
                .pipeline_settings_set(&env.app(&app).await?, days.into(), pk.get())
                .await;
            pk.save()?;
            to_json(&out?)?
        }
        PipelineCmd::Runs { app } => env.client.pipeline_runs(&env.app(&app).await?).await?,
        PipelineCmd::Receipt {
            app,
            run,
            verify,
            out,
        } => receipt(env, &env.app(&app).await?, &run, verify, out.as_deref()).await?,
        PipelineCmd::Logs {
            app,
            run,
            step,
            index,
        } => {
            let app = env.app(&app).await?;
            let view = env.client.pipeline_run(&app, &run).await?;
            crate::run::print_log(env, &app, &step_run(&view, &step, index)?, None).await?;
            Value::Null
        }
        PipelineCmd::Download { app, run, out } => {
            download_outputs(env, &env.app(&app).await?, &run, &out).await?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn a_step_names_the_compute_run_of_each_item() {
        let view = json!({ "steps": { "a": { "runs": ["r0", "r1"] } } });
        assert_eq!(step_run(&view, "a", 1).unwrap(), "r1");
        assert!(step_run(&view, "a", 2).is_err());
        assert!(step_run(&view, "b", 0).is_err());
    }

    #[test]
    fn counts_are_whole_numbers_given_once() {
        assert_eq!(
            parse_counts(&strings(&["docs=10", "imgs=0"])).unwrap(),
            json!({ "docs": 10, "imgs": 0 })
        );
        assert!(parse_counts(&strings(&["docs=ten"])).is_err());
        assert!(parse_counts(&strings(&["docs=1", "docs=2"])).is_err());
        assert!(parse_counts(&strings(&["=3"])).is_err());
    }

    #[test]
    fn a_receipts_outputs_are_those_of_the_runs_that_ran() {
        use calimero_client::receipt::{CachedRun, FileRef, ProofUsage, StepReceipt, StepRunProof};
        let proof = StepRunProof {
            run: "r.a.0".into(),
            step: "a".into(),
            index: 0,
            outcome: "done".into(),
            attempt: 1,
            node: None,
            job_key: None,
            assignment_digest: None,
            report_sha256: None,
            signature: None,
            outputs: vec![FileRef {
                id: "f1".into(),
                size: 1,
                sha256: "h1".into(),
            }],
            usage: ProofUsage::default(),
            job: None,
        };
        let step = StepReceipt {
            status: "succeeded".into(),
            reason: None,
            runs: vec![
                RunEntry::Ran(Box::new(proof)),
                RunEntry::Cached(CachedRun {
                    index: 1,
                    cached: true,
                    cache_key: "k".into(),
                }),
            ],
        };
        let receipt: PipelineReceipt = serde_json::from_value(json!({
            "version": 1, "cluster": "c", "app": "a", "run": "r", "pipeline": "p",
            "release": "1", "pipelineHash": "h", "modules": {}, "inputs": {}, "params": {},
            "state": "succeeded", "startTsMs": 1, "endTsMs": 2,
            "steps": { "a": serde_json::to_value(step).unwrap() },
        }))
        .unwrap();
        assert_eq!(receipt_outputs(&receipt), vec![("a", "f1", "h1")]);
    }

    #[test]
    fn inputs_bind_names_to_file_ids() {
        let v = parse_inputs(&strings(&["docs=a,b", "docs=c", "model=m"])).unwrap();
        assert_eq!(v, json!({ "docs": ["a", "b", "c"], "model": ["m"] }));
        assert!(parse_inputs(&strings(&["docs"])).is_err());
        assert!(parse_inputs(&strings(&["=a"])).is_err());
    }

    #[test]
    fn limits_name_a_step_and_a_field_and_a_whole_number() {
        let v = parse_limits(&strings(&["a.fuel=9", "a.wallSecs=3", "b.memoryMib=64"])).unwrap();
        assert_eq!(
            v,
            json!({ "a": { "fuel": 9, "wallSecs": 3 }, "b": { "memoryMib": 64 } })
        );
        assert_eq!(parse_limits(&[]).unwrap(), json!({}));
        for bad in [
            &["fuel=9"][..],
            &["a.fuel=x"],
            &["a.fuel"],
            &[".fuel=1"],
            &["a.fuel=1", "a.fuel=2"],
        ] {
            assert!(parse_limits(&strings(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_usage_budget_is_sent_as_the_decimal_text_given() {
        let usage = max_usage(Some("5000"), Some("60000"));
        let body = start_body(&strings(&["docs=a"]), &[], usage).unwrap();
        assert_eq!(
            body["maxUsage"],
            json!({ "fuel": "5000", "wallMs": "60000" })
        );
        assert_eq!(body["inputs"], json!({ "docs": ["a"] }));
        assert!(start_body(&[], &[], None)
            .unwrap()
            .get("maxUsage")
            .is_none());
        assert_eq!(max_usage(Some("1"), None), None);
    }

    #[test]
    fn the_fuel_and_wall_budgets_are_given_together() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: PipelineCmd,
        }
        let parse = |extra: &[&str]| {
            let args = ["pipeline", "run", "app", "p"];
            Cli::try_parse_from(args.iter().chain(extra))
        };
        assert!(parse(&["--max-fuel", "1", "--max-wall-ms", "2"]).is_ok());
        assert!(parse(&[]).is_ok());
        assert!(parse(&["--max-fuel", "1"]).is_err());
        assert!(parse(&["--max-wall-ms", "2"]).is_err());
    }

    #[test]
    fn params_read_numbers_and_booleans_and_keep_the_rest_as_text() {
        let v = parse_params(&strings(&[
            "t=0.5",
            "on=true",
            "mode=fast",
            "n=\"7\"",
            "s=1e",
        ]))
        .unwrap();
        assert_eq!(
            v,
            json!({ "t": 0.5, "on": true, "mode": "fast", "n": "\"7\"", "s": "1e" })
        );
        assert!(parse_params(&strings(&["t=1", "t=2"])).is_err());
        assert!(parse_params(&strings(&["t"])).is_err());
    }
}
