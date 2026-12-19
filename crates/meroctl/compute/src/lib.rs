//! `meroctl local compute run`: one compute method on a compute component alone, with the engine, caps
//! and determinism of a job node and plain files in place of sealed ones.
//!
//! Spec: [Compute actions](https://calimero-network.github.io/core/build/guides/compute-actions/),
//! [The job node](https://calimero-network.github.io/core/protocol/compute-actions/#the-job-node).

mod files;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, PoisonError};

use base64::Engine as _;
use calimero_app_engine_wasmtime::{ending_of, ComputeRun, Ending, Measured, WasmtimeEngine};
use calimero_app_host::{
    Caller, ComputeCaps, Engine, MethodKind, Outcome, PrepareError, Prepared, Progress, Status,
};
use clap::Args;
use eyre::{bail, eyre, Result};

use files::{Input, LocalFiles, Produced};

const START_TS_MS: u64 = 1_800_000_000_000; // the fixed clock of every run
const DEFAULT_SEED: [u8; 32] = [0; 32]; // the randomness seed without `--seed`
const IDENTITY: &str = "local"; // the app, run and owner of a local run
const SECOND_DIR: &str = ".second"; // where `--twice` writes its second run, removed after
const BYTES_PER_GIB: f64 = 1_073_741_824.0;

/// `run`'s arguments, what `meroctl local compute run` takes.
#[derive(Debug, Args)]
pub struct RunArgs {
    /// The compute component (`compute.component.wasm` from `meroctl app build`)
    pub component: PathBuf,
    /// The compute method, by its ABI name
    #[arg(long)]
    pub method: String,
    /// The method's arguments: JSON text, or `@file`
    #[arg(long)]
    pub args: Option<String>,
    /// An input file; repeat for several, in the order the run sees them
    #[arg(long = "input")]
    pub inputs: Vec<PathBuf>,
    /// Where outputs go, as `output-<i>` in the order the run finished them
    #[arg(long)]
    pub out: PathBuf,
    /// The randomness seed, 64 hex digits
    #[arg(long)]
    pub seed: Option<String>,
    /// Run twice and fail if the outputs or the result differ
    #[arg(long)]
    pub twice: bool,
}

/// What one run left.
struct Ran {
    outcome: Outcome,
    measured: Measured,
    outputs: Vec<Produced>,
}

/// Everything the two runs of `--twice` share.
struct Setup {
    engine: WasmtimeEngine,
    prepared: Prepared,
    method: String,
    caps: ComputeCaps,
    args: Vec<u8>,
    seed: [u8; 32],
    inputs: Vec<Input>,
}

/// Runs `run` and reports an error as the command line does: on stderr, exit 1.
pub fn main_run(
    RunArgs {
        component,
        method,
        args,
        inputs,
        out,
        seed,
        twice,
    }: RunArgs,
) -> ExitCode {
    match run(
        &component,
        method,
        args,
        &inputs,
        &out,
        seed.as_deref(),
        twice,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    component: &Path,
    method: String,
    args: Option<String>,
    inputs: &[PathBuf],
    out: &Path,
    seed: Option<&str>,
    twice: bool,
) -> Result<()> {
    let engine = WasmtimeEngine::for_compute()?;
    let prepared = prepare(&engine, component)?;
    let caps = caps_of(&prepared, &method)?;
    let setup = Setup {
        engine,
        prepared,
        method,
        caps,
        args: read_args(args)?,
        seed: seed.map_or(Ok(DEFAULT_SEED), parse_seed)?,
        inputs: inputs
            .iter()
            .map(|p| Input::read(p))
            .collect::<Result<_>>()?,
    };

    clear_outputs(out)?;
    let first = setup.run(out, true)?;
    print_logs(&first);
    if let Err(reason) = settle(&first) {
        for o in &first.outputs {
            let _ = std::fs::remove_file(&o.path);
        }
        bail!("{reason}");
    }
    report(&first);
    if twice {
        let scratch = out.join(SECOND_DIR);
        let second = setup.run(&scratch, false);
        let _ = std::fs::remove_dir_all(&scratch);
        let second = second?;
        settle(&second).map_err(|reason| eyre!("the second run {reason}"))?;
        let differences = differences(
            (&first.outcome.result, &first.outputs),
            (&second.outcome.result, &second.outputs),
        );
        if !differences.is_empty() {
            bail!("the two runs differ: {}", differences.join("; "));
        }
        println!("both runs are identical");
    }
    Ok(())
}

impl Setup {
    /// One run writing its outputs into `dir`, its progress printed as it is reported if `live`.
    fn run(&self, dir: &Path, live: bool) -> Result<Ran> {
        std::fs::create_dir_all(dir)?;
        let files = Arc::new(LocalFiles::new(self.inputs.clone(), dir.to_owned()));
        let produced = files.produced();
        let progress: Progress = Arc::new(move |percent, step| {
            if live {
                println!("progress: {percent}% {step}");
                let _ = std::io::stdout().flush();
            }
        });
        let run = ComputeRun {
            app: IDENTITY.to_owned(),
            run: IDENTITY.to_owned(),
            owner: IDENTITY.to_owned(),
            method: self.method.clone(),
            args: self.args.clone(),
            caller: Caller::System,
            start_ts_ms: START_TS_MS,
            seed: self.seed,
            inputs: self.inputs.iter().map(|i| i.id.clone()).collect(),
            caps: self.caps.clone(),
            keep_logs: true,
        };
        // On a thread of its own, as a job node runs it: `meroctl` runs inside a tokio
        // runtime, and wasmtime-wasi blocks on the current runtime when the module writes to
        // stdout or stderr, which panics on a runtime's own thread.
        let (outcome, measured) = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    self.engine.run_compute(
                        &self.prepared,
                        run,
                        files,
                        progress,
                        Arc::new(AtomicBool::new(false)),
                    )
                })
                .join()
                .map_err(|_| eyre!("the run's thread panicked"))
        })??;
        let outputs = std::mem::take(&mut *produced.lock().unwrap_or_else(PoisonError::into_inner));
        Ok(Ran {
            outcome,
            measured,
            outputs,
        })
    }
}

/// Removes the `output-*` files an earlier run left in `out`, so only this run's outputs remain.
fn clear_outputs(out: &Path) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(out) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("output-") {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// `--args` as bytes: JSON text, or the content of the file after an `@`.
fn read_args(args: Option<String>) -> Result<Vec<u8>> {
    Ok(match args {
        None => Vec::new(),
        Some(a) => match a.strip_prefix('@') {
            Some(file) => std::fs::read(file).map_err(|e| eyre!("cannot read {file}: {e}"))?,
            None => a.into_bytes(),
        },
    })
}

/// Prepares the component on the compute engine, which refuses an app component.
fn prepare(engine: &WasmtimeEngine, component: &Path) -> Result<Prepared> {
    let bytes =
        std::fs::read(component).map_err(|e| eyre!("cannot read {}: {e}", component.display()))?;
    engine.prepare("local", &bytes).map_err(|e| match e {
        PrepareError::ForbiddenImport(import) => eyre!(
            "{} is not a compute component: it imports {import}, which a compute run cannot use \
             (an app component? mero-app-build writes the compute one as compute.component.wasm \
             beside --out)",
            component.display()
        ),
        other => eyre!("{} cannot be prepared: {other}", component.display()),
    })
}

/// The caps the component's ABI declares for `method`.
fn caps_of(prepared: &Prepared, method: &str) -> Result<ComputeCaps> {
    let methods = &prepared.abi.methods;
    match methods.get(method).map(|m| &m.kind) {
        Some(MethodKind::Compute(caps)) => Ok(caps.clone()),
        _ => {
            let known: Vec<&str> = methods
                .iter()
                .filter(|(_, m)| matches!(m.kind, MethodKind::Compute(_)))
                .map(|(name, _)| name.as_str())
                .collect();
            bail!(
                "the component has no compute method {method:?}; it has: {}",
                known.join(", ")
            )
        }
    }
}

fn parse_seed(text: &str) -> Result<[u8; 32]> {
    hex::decode(text)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| eyre!("--seed is 64 hex digits (32 bytes)"))
}

/// Why a run did not end `Ok`, named as a job node's report names it.
fn settle(ran: &Ran) -> std::result::Result<(), String> {
    let status = &ran.outcome.status;
    let reason = match ending_of(status) {
        Ending::Done => return Ok(()),
        Ending::Failed(reason) => reason.as_str(),
        Ending::Lost => "lost",
    };
    let detail = match status {
        Status::Trap { detail, .. } => format!(" ({detail})"),
        Status::AppError { code, message } => format!(" ({code}: {message})"),
        Status::Ok => String::new(),
    };
    Err(format!("failed: {reason}{detail}"))
}

/// What differs between two runs of one assignment: their result and their outputs.
fn differences(a: (&[u8], &[Produced]), b: (&[u8], &[Produced])) -> Vec<String> {
    let mut out = Vec::new();
    if a.0 != b.0 {
        out.push("the result differs".to_owned());
    }
    if a.1.len() != b.1.len() {
        out.push(format!("{} outputs against {}", a.1.len(), b.1.len()));
    }
    for (i, (x, y)) in a.1.iter().zip(b.1).enumerate() {
        if (x.size, &x.sha256) != (y.size, &y.sha256) {
            out.push(format!("output-{i} differs"));
        }
    }
    out
}

/// The module's log lines (stdout, stderr, `log`) on stderr, a failed run's included. A
/// cluster keeps none, so this is where a developer reads them.
fn print_logs(ran: &Ran) {
    for line in &ran.outcome.logs {
        eprintln!("log: {line}");
    }
}

fn report(ran: &Ran) {
    let result = &ran.outcome.result;
    println!(
        "result (base64): {}",
        base64::engine::general_purpose::STANDARD.encode(result)
    );
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(result) {
        println!("result: {json:#}");
    }
    for o in &ran.outputs {
        println!("output: {} ({} bytes)", o.path.display(), o.size);
    }
    let usage = &ran.outcome.usage;
    let gib_seconds = usage.peak_memory as f64 * ran.measured.wall.as_secs_f64() / BYTES_PER_GIB;
    println!(
        "usage: {:.3} cpu seconds, {gib_seconds:.6} GiB-seconds, {} fuel",
        ran.measured.cpu.as_secs_f64(),
        usage.fuel
    );
}

/// Local benchmark only: prepares `component` once, then for each count in `slots` keeps that
/// many runs of `method` going on their own threads for `secs`, as a job node with that many
/// slots would, and prints runs per second and each run's CPU, wall time and peak memory.
#[doc(hidden)]
pub fn bench_slots(
    component: &Path,
    method: &str,
    inputs: &[PathBuf],
    slots: &[usize],
    secs: f64,
) -> Result<Vec<serde_json::Value>> {
    use std::time::{Duration, Instant};
    let engine = WasmtimeEngine::for_compute()?;
    let prepared = prepare(&engine, component)?;
    let caps = caps_of(&prepared, method)?;
    let setup = Arc::new(Setup {
        engine,
        prepared,
        method: method.to_owned(),
        caps,
        args: b"{}".to_vec(),
        seed: DEFAULT_SEED,
        inputs: inputs
            .iter()
            .map(|p| Input::read(p))
            .collect::<Result<_>>()?,
    });
    let scratch = std::env::temp_dir().join("bench-slots");
    // Warm-up: one run, so instance pools and page caches are hot.
    let _ = setup.run(&scratch.join("warm"), false)?;
    let mut rows = Vec::new();
    for &n in slots {
        let deadline = Instant::now() + Duration::from_secs_f64(secs);
        let start = Instant::now();
        let results: Vec<Vec<(f64, f64, u64)>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..n)
                .map(|t| {
                    let setup = Arc::clone(&setup);
                    let dir = scratch.join(format!("s{n}-t{t}"));
                    s.spawn(move || {
                        let mut out = Vec::new();
                        while Instant::now() < deadline {
                            let _ = std::fs::remove_dir_all(&dir);
                            let ran = setup.run(&dir, false).expect("run");
                            out.push((
                                ran.measured.cpu.as_secs_f64(),
                                ran.measured.wall.as_secs_f64(),
                                ran.outcome.usage.peak_memory,
                            ));
                        }
                        out
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("a bench thread panicked"))
                .collect()
        });
        let elapsed = start.elapsed().as_secs_f64();
        let all: Vec<_> = results.into_iter().flatten().collect();
        let runs = all.len() as f64;
        let mean = |f: &dyn Fn(&(f64, f64, u64)) -> f64| all.iter().map(f).sum::<f64>() / runs;
        let cpu = mean(&|r| r.0);
        let wall = mean(&|r| r.1);
        let peak = all.iter().map(|r| r.2).max().unwrap_or(0);
        println!(
            "slots {n:>2}: {runs:>5} runs in {elapsed:.1} s = {:>7.2} runs/s; per run cpu {:.3} s, wall {:.3} s, peak memory {:.1} MiB",
            runs / elapsed, cpu, wall, peak as f64 / 1048576.0
        );
        rows.push(serde_json::json!({
            "slots": n, "runs": runs, "seconds": elapsed, "runsPerSecond": runs / elapsed,
            "cpuPerRun": cpu, "wallPerRun": wall, "peakMemoryBytes": peak,
        }));
    }
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(size: u64, hash: u8) -> Produced {
        Produced {
            path: PathBuf::new(),
            size,
            sha256: vec![hash; 32],
        }
    }

    #[test]
    fn identical_runs_differ_in_nothing() {
        let outputs = [output(3, 1), output(4, 2)];
        assert!(differences((b"r", &outputs), (b"r", &outputs)).is_empty());
    }

    #[test]
    fn differing_runs_are_told_apart_by_what_differs() {
        let (a, b) = ([output(3, 1), output(4, 2)], [output(3, 1), output(4, 9)]);
        assert_eq!(differences((b"r", &a), (b"r", &b)), ["output-1 differs"]);
        assert_eq!(
            differences((b"r", &a), (b"x", &a[..1])),
            ["the result differs", "2 outputs against 1"]
        );
    }
}
