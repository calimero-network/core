//! The cluster tests' compute fixture: `digest` streams every input and writes one output,
//! and `onDone` receives the run's outcome and keeps its outputs by `BlobRef`, which is what
//! retains them. The output is the input XOR the run's seeded random stream, so two runs of
//! one assignment write the same bytes. `spin`, `hog`, `burn` and `peek` each break one
//! limit of a run. `runner` drives a job through two ticks; `chain` through two steps of
//! `append`, `redacting` through a step of the `com.test.redact` package, and `endless`
//! through `linger` steps until the job is cancelled.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use calimero_sdk::blob::BlobRef;
use calimero_sdk::compute::{self, ComputeOutcome, ComputeStatus, RunId};
use calimero_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[app::error]
pub enum Error {
    Failed,
}

/// One read or write call's size.
const PIECE: usize = 64 * 1024;

/// The bytes the result method of `digestMake` writes.
pub const MADE: &[u8] = b"made by the result method";

/// A job tick's command list, as the node reads a runner's result.
#[derive(Serialize, AbiType)]
pub struct Commands {
    v: u32,
    state: Option<String>,
    commands: Vec<Command>,
}

#[derive(Serialize, AbiType)]
#[serde(rename_all = "lowercase")]
pub enum Command {
    Start {
        step: String,
        method: String,
        args: Option<RedactArgs>,
        inputs: Vec<String>,
    },
    Deliver {
        file: String,
        name: String,
    },
    Finish {},
}

/// The arguments of `com.test.redact`'s `redact`.
#[derive(Serialize, AbiType)]
pub struct RedactArgs {
    policy: RedactPolicy,
    job: String,
    start: u32,
    rows: u32,
}

#[derive(Serialize, AbiType)]
pub struct RedactPolicy {
    salt: String,
    columns: BTreeMap<String, String>,
}

/// How a step of the last tick ended, as a tick's arguments name it.
#[derive(Deserialize, AbiType)]
pub struct StepEnd {
    status: String,
    reason: Option<String>,
    outputs: Vec<String>,
}

const REDACT: &str = "com.test.redact@1.0.0:redact"; // the package step `redacting` starts

/// The one output of the last tick's only step, when it ended done.
fn done_output(steps: &[StepEnd]) -> Option<String> {
    match steps {
        [s] if s.status == "done" && s.reason.is_none() => s.outputs.first().cloned(),
        _ => None,
    }
}

#[app::state(version = 1)]
pub struct Compute {
    done: Counter,
    pings: Counter,
    /// The outputs kept, by id: a reference in state retains one.
    kept: UnorderedMap<String, BlobRef>,
    /// What each run's outcome said, by run id: JSON text.
    outcomes: UnorderedMap<String, String>,
    /// What `onThen` got from starting the next run, by the finished run's id: the new run's
    /// id or the error text.
    chained: UnorderedMap<String, String>,
    /// What each job delivery said, by `<job>:<index>`: JSON text.
    deliveries: UnorderedMap<String, String>,
}

#[app::logic]
impl Compute {
    #[app::init]
    pub fn init() -> app::Result<Self> {
        Ok(Self::load())
    }

    /// Streams every input into one output (input XOR a seeded keystream) and returns the
    /// SHA-256 of each input in order.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 256, wall_secs = 60, result = "on_done")]
    pub fn digest() -> app::Result<Vec<String>> {
        digest_inputs()
    }

    /// [`Compute::digest`] with a 10 s wall cap: the tests that wait for a run's ceiling (wall cap,
    /// grace and outage credit) wait that much less.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 256, wall_secs = 10, result = "on_done")]
    pub fn digest_brief() -> app::Result<Vec<String>> {
        digest_inputs()
    }

    /// [`Compute::digest`] whose result method keeps no output.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 256, wall_secs = 60, result = "on_drop")]
    pub fn digest_unkept() -> app::Result<Vec<String>> {
        digest_inputs()
    }

    /// [`Compute::digest`] whose result method starts another `digest` run.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 256, wall_secs = 60, result = "on_then")]
    pub fn digest_then() -> app::Result<Vec<String>> {
        digest_inputs()
    }

    /// [`Compute::digest`] whose result method also makes a file of [`MADE`].
    #[app::compute(fuel = 20_000_000_000, memory_mib = 256, wall_secs = 60, result = "on_make")]
    pub fn digest_make() -> app::Result<Vec<String>> {
        digest_inputs()
    }

    /// Copies each input to the output and returns the bytes copied; fails if an input holds
    /// `fail`.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn check() -> app::Result<u64> {
        let mut writer = calimero_sdk::files::create()?;
        let mut total = 0u64;
        for id in compute::inputs() {
            let mut bytes = Vec::new();
            calimero_sdk::files::open(&id)?.read_to_end(&mut bytes)?;
            if bytes.windows(4).any(|w| w == b"fail") {
                app::bail!(Error::Failed);
            }
            writer.write_all(&bytes)?;
            total += bytes.len() as u64;
        }
        writer.finish()?;
        Ok(total)
    }

    /// Copies each input to the output and one more byte, so the output is never an input.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn append() -> app::Result<u64> {
        let mut writer = calimero_sdk::files::create()?;
        let mut total = 0u64;
        for id in compute::inputs() {
            total += std::io::copy(&mut calimero_sdk::files::open(&id)?, &mut writer)?;
        }
        writer.write_all(b"!")?;
        writer.finish()?;
        Ok(total)
    }

    /// A job's runner: the first tick checks the yaml and keeps a state file; the tick that reads
    /// it delivers it and finishes.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn runner(tick: u32, state: bool, steps: Vec<StepEnd>) -> app::Result<Commands> {
        let inputs = compute::inputs();
        let mut yaml = Vec::new();
        calimero_sdk::files::open(&inputs[0])?.read_to_end(&mut yaml)?;
        if yaml != b"steps: []" || !steps.is_empty() || state != (tick > 0) {
            app::bail!(Error::Failed);
        }
        if !state {
            let mut writer = calimero_sdk::files::create()?;
            writer.write_all(b"state")?;
            let kept = writer.finish()?;
            return Ok(Commands {
                v: 1,
                state: Some(kept.id()),
                commands: Vec::new(),
            });
        }
        let delivered = Command::Deliver {
            file: inputs[1].id(),
            name: "state.txt".into(),
        };
        Ok(Commands {
            v: 1,
            state: None,
            commands: vec![delivered, Command::Finish {}],
        })
    }

    /// A job's runner over two steps: `append` the yaml, `append` what that made, deliver it.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn chain(tick: u32, state: bool, steps: Vec<StepEnd>) -> app::Result<Commands> {
        let start = |step: &str, input: String| Command::Start {
            step: step.into(),
            method: "append".into(),
            args: None,
            inputs: vec![input],
        };
        let commands = match (tick, done_output(&steps)) {
            (0, None) if steps.is_empty() => vec![start("a", compute::inputs()[0].id())],
            (1, Some(made)) => vec![start("b", made)],
            (2, Some(made)) => vec![
                Command::Deliver {
                    file: made,
                    name: "out.txt".into(),
                },
                Command::Finish {},
            ],
            _ => app::bail!(Error::Failed),
        };
        let _ = state;
        Ok(Commands {
            v: 1,
            state: None,
            commands,
        })
    }

    /// A job's runner over one step: `append` the file whose id the yaml holds, deliver what it made.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn through(tick: u32, state: bool, steps: Vec<StepEnd>) -> app::Result<Commands> {
        let commands = match (tick, done_output(&steps)) {
            (0, None) if steps.is_empty() => {
                let mut yaml = String::new();
                calimero_sdk::files::open(&compute::inputs()[0])?.read_to_string(&mut yaml)?;
                vec![Command::Start {
                    step: "a".into(),
                    method: "append".into(),
                    args: None,
                    inputs: vec![yaml.trim().to_owned()],
                }]
            }
            (1, Some(made)) => vec![
                Command::Deliver {
                    file: made,
                    name: "out.bin".into(),
                },
                Command::Finish {},
            ],
            _ => app::bail!(Error::Failed),
        };
        let _ = state;
        Ok(Commands {
            v: 1,
            state: None,
            commands,
        })
    }

    /// A job's runner over one step of the `com.test.redact` package, which empties the yaml's
    /// `secret` cells; it delivers what that made.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn redacting(tick: u32, state: bool, steps: Vec<StepEnd>) -> app::Result<Commands> {
        let args = RedactArgs {
            policy: RedactPolicy {
                salt: "s".into(),
                columns: [("secret".to_owned(), "drop".to_owned())].into_iter().collect(),
            },
            job: "j".into(),
            start: 0,
            rows: 100,
        };
        let commands = match (tick, done_output(&steps)) {
            (0, None) if steps.is_empty() => vec![Command::Start {
                step: "r".into(),
                method: REDACT.into(),
                args: Some(args),
                inputs: vec![compute::inputs()[0].id()],
            }],
            (1, Some(made)) => vec![
                Command::Deliver {
                    file: made,
                    name: "redacted.csv".into(),
                },
                Command::Finish {},
            ],
            _ => app::bail!(Error::Failed),
        };
        let _ = state;
        Ok(Commands {
            v: 1,
            state: None,
            commands,
        })
    }

    /// A job's runner that starts a `linger` step on every tick, so its job runs until cancelled.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn endless(tick: u32, state: bool, steps: Vec<StepEnd>) -> app::Result<Commands> {
        let _ = (tick, state, steps);
        let linger = Command::Start {
            step: "l".into(),
            method: "linger".into(),
            args: None,
            inputs: Vec::new(),
        };
        Ok(Commands {
            v: 1,
            state: None,
            commands: vec![linger],
        })
    }

    /// Loops until its run is stopped, so a test cancels it while it runs.
    #[app::compute(fuel = 100_000_000_000, memory_mib = 64, wall_secs = 120, result = "on_done")]
    pub fn linger() -> app::Result<()> {
        let mut n = 0u64;
        loop {
            n = std::hint::black_box(n.wrapping_add(1));
        }
    }

    /// Returns its argument.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn echo(value: Vec<String>) -> app::Result<Vec<String>> {
        Ok(value)
    }

    /// Loops until the wall clock ends it.
    #[app::compute(fuel = 1_000_000_000_000, memory_mib = 64, wall_secs = 2, result = "on_done")]
    pub fn spin() -> app::Result<()> {
        let mut n = 0u64;
        loop {
            n = std::hint::black_box(n.wrapping_add(1));
        }
    }

    /// Grows memory until the run's memory cap refuses it.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn hog() -> app::Result<u64> {
        let mut held: Vec<Vec<u8>> = Vec::new();
        loop {
            held.push(std::hint::black_box(vec![1u8; 1 << 20]));
        }
    }

    /// Loops until its small fuel cap ends it.
    #[app::compute(fuel = 1_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn burn() -> app::Result<()> {
        let mut n = 0u64;
        loop {
            n = std::hint::black_box(n.wrapping_add(1));
        }
    }

    /// Returns more bytes than a run may hand back.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn big() -> app::Result<Vec<u8>> {
        Ok(vec![7u8; 70_000])
    }

    /// Logs two lines and returns.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn chatter() -> app::Result<u64> {
        calimero_sdk::env::log("first line");
        calimero_sdk::env::log("second line");
        Ok(2)
    }

    /// Logs a line, then fails with an app error.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn fail_loudly() -> app::Result<u64> {
        calimero_sdk::env::log("about to fail");
        app::bail!(Error::Failed)
    }

    /// Returns without logging.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn quiet() -> app::Result<u64> {
        Ok(0)
    }

    /// Opens the file `id`, which a test names outside the run's inputs.
    #[app::compute(fuel = 20_000_000_000, memory_mib = 64, wall_secs = 30, result = "on_done")]
    pub fn peek(id: BlobRef) -> app::Result<u64> {
        let _reader = calimero_sdk::files::open(&id)?;
        Ok(0)
    }

    /// Starts a `digest` run over `inputs`; the same inputs while it is active answer its id.
    pub fn start_digest(&mut self, inputs: Vec<BlobRef>) -> app::Result<RunId> {
        compute::start("digest", &(), &inputs)
    }

    /// Starts a `digestBrief` run over `inputs`.
    pub fn start_digest_brief(&mut self, inputs: Vec<BlobRef>) -> app::Result<RunId> {
        compute::start("digestBrief", &(), &inputs)
    }

    /// Starts a `digestUnkept` run over `inputs`.
    pub fn start_unkept(&mut self, inputs: Vec<BlobRef>) -> app::Result<RunId> {
        compute::start("digestUnkept", &(), &inputs)
    }

    /// Starts a `digestThen` run over `inputs`.
    pub fn start_digest_then(&mut self, inputs: Vec<BlobRef>) -> app::Result<RunId> {
        compute::start("digestThen", &(), &inputs)
    }

    /// Starts a `digestMake` run over `inputs`.
    pub fn start_make(&mut self, inputs: Vec<BlobRef>) -> app::Result<RunId> {
        compute::start("digestMake", &(), &inputs)
    }

    /// Starts a `check` run over `inputs`.
    pub fn start_check(&mut self, inputs: Vec<BlobRef>) -> app::Result<RunId> {
        compute::start("check", &(), &inputs)
    }

    /// Starts an `append` run over `inputs`.
    pub fn start_append(&mut self, inputs: Vec<BlobRef>) -> app::Result<RunId> {
        compute::start("append", &(), &inputs)
    }

    /// Makes one file of the files `ids` the app holds, in this order, and keeps it.
    pub fn join_files(&mut self, ids: Vec<BlobRef>) -> app::Result<String> {
        let joined = calimero_sdk::files::join(&ids)?;
        self.kept.insert(&joined.to_string(), &joined)?;
        Ok(joined.to_string())
    }

    /// Keeps the byte body of the call and answers its id; none when the call carried no body.
    #[app::accepts_body]
    pub fn put_body(&mut self) -> app::Result<Option<String>> {
        let Some(id) = calimero_sdk::files::body() else {
            return Ok(None);
        };
        self.kept.insert(&id.to_string(), &id)?;
        Ok(Some(id.to_string()))
    }

    /// Keeps the refs another app sent and answers how many.
    #[app::allow(app = "*")]
    #[app::accepts_body]
    pub fn take_bytes(&mut self) -> app::Result<u64> {
        let refs = calimero_sdk::files::received();
        for id in &refs {
            self.kept.insert(&id.to_string(), id)?;
        }
        Ok(refs.len() as u64)
    }

    /// The SHA-256 of the file `id`, read in a view.
    #[app::view]
    pub fn read_file(&self, id: BlobRef) -> app::Result<String> {
        let mut bytes = Vec::new();
        calimero_sdk::files::open(&id)?.read_to_end(&mut bytes)?;
        Ok(hex(&Sha256::digest(&bytes)))
    }

    /// Answers the view with the whole file `id` as a stream.
    #[app::view]
    pub fn stream_one(&self, id: BlobRef) -> app::Result<()> {
        app::stream(&[calimero_sdk::files::StreamPart {
            file: id,
            range: None,
        }])
    }

    /// Starts the argument-less compute method `method` with no input.
    pub fn start_run(&mut self, method: String) -> app::Result<RunId> {
        compute::start(&method, &(), &[])
    }

    /// Submits a job of `runner` over `yaml` and `inputs`, its fuel lowered to `fuel` when given;
    /// answers its id, or `refused:<code>`.
    pub fn submit_job(
        &mut self,
        runner: String,
        yaml: BlobRef,
        inputs: Vec<BlobRef>,
        fuel: Option<u64>,
    ) -> app::Result<String> {
        let job = compute::JobSubmit {
            runner: &runner,
            yaml: &yaml,
            inputs: &inputs,
            max_usage: fuel.map(|f| (f, u64::MAX)),
        };
        Ok(compute::submit_job(job).unwrap_or_else(|code| format!("refused:{code}")))
    }

    /// Job `job`'s state in lowercase, or `refused:<code>`.
    #[app::view]
    pub fn job_state(&self, job: String) -> app::Result<String> {
        Ok(compute::job_status(&job).map_or_else(
            |code| format!("refused:{code}"),
            |s| format!("{:?}", s.state).to_lowercase(),
        ))
    }

    /// Cancels job `job` as its submitter: `ok`, or the refusal's code.
    pub fn cancel_job(&mut self, job: String) -> app::Result<String> {
        Ok(compute::cancel_job(&job).map_or_else(|code| code, |()| "ok".to_owned()))
    }

    /// [`Self::cancel`], then [`Self::cancel_job`]: reads the app's runs, then its jobs.
    pub fn cancel_both(&mut self, run: RunId, job: String) -> app::Result<String> {
        compute::cancel(&run)?;
        self.cancel_job(job)
    }

    /// Releases job `job` as its submitter: `ok`, or the refusal's code.
    pub fn release_job(&mut self, job: String) -> app::Result<String> {
        Ok(compute::release_job(&job).map_or_else(|code| code, |()| "ok".to_owned()))
    }

    /// Resumes job `job` as its submitter or the app's owner: the new job's id, or the refusal's code.
    pub fn resume_job(&mut self, job: String) -> app::Result<String> {
        Ok(compute::resume_job(&job, None).unwrap_or_else(|code| code))
    }

    /// Job `job`'s signed receipt JSON, or `refused:<code>`.
    #[app::view]
    pub fn job_receipt(&self, job: String, evidence: bool) -> app::Result<String> {
        Ok(compute::job_receipt(&job, evidence).unwrap_or_else(|code| format!("refused:{code}")))
    }

    /// `job_receipt` asked from a logged call, which refuses it.
    pub fn job_receipt_in_call(&mut self, job: String) -> app::Result<String> {
        Ok(compute::job_receipt(&job, false).unwrap_or_else(|code| format!("refused:{code}")))
    }

    /// Asks for the active run `run` to end.
    pub fn cancel(&mut self, run: RunId) -> app::Result<()> {
        compute::cancel(&run)
    }

    /// Keeps a job's delivered file and records what its delivery said; a job's end is recorded
    /// under `<job>:end`.
    #[app::job_delivery]
    pub fn on_delivered(&mut self, delivery: compute::JobDelivery) -> app::Result<()> {
        if let Some(end) = &delivery.end {
            let text = serde_json::json!({
                "state": end.state,
                "reason": end.reason,
                "delivered": end.delivered,
                "dropped": end.dropped,
                "droppedCodes": end.dropped_codes,
            });
            self.deliveries
                .insert(&format!("{}:end", delivery.job), &text.to_string())?;
            return Ok(());
        }
        let files = calimero_sdk::files::received();
        for id in &files {
            self.kept.insert(&id.to_string(), id)?;
        }
        let text = serde_json::json!({
            "name": delivery.name,
            "submitter": delivery.submitter,
            "via": delivery.via,
            "files": files.iter().map(ToString::to_string).collect::<Vec<_>>(),
        });
        let key = format!("{}:{}", delivery.job, delivery.index);
        self.deliveries.insert(&key, &text.to_string())?;
        Ok(())
    }

    /// What delivery `index` of job `job` said, once it reached the app.
    #[app::view]
    pub fn delivery(&self, job: String, index: u32) -> app::Result<Option<String>> {
        Ok(self.deliveries.get(&format!("{job}:{index}"))?)
    }

    /// What job `job`'s final delivery said, once it reached the app.
    #[app::view]
    pub fn job_end(&self, job: String) -> app::Result<Option<String>> {
        Ok(self.deliveries.get(&format!("{job}:end"))?)
    }

    /// Receives the outcome of a run, keeps its outputs and records what it said; an output a
    /// result method does not store is collected.
    #[app::compute_result]
    pub fn on_done(&mut self, outcome: ComputeOutcome) -> app::Result<()> {
        let status = match outcome.status {
            ComputeStatus::Done => "done",
            ComputeStatus::Failed => "failed",
            ComputeStatus::Cancelled => "cancelled",
        };
        if outcome.status == ComputeStatus::Done {
            for output in &outcome.outputs {
                self.kept.insert(&output.id.id(), &output.id)?;
            }
        }
        let text = serde_json::json!({
            "run": outcome.run,
            "status": status,
            "reason": outcome.reason,
            "attempt": outcome.attempt,
            "result": outcome.result,
            "output": outcome.outputs.first().map(|o| o.id.id()),
            "sha256": outcome.outputs.first().map(|o| o.sha256.clone()),
            "outputs": outcome.outputs.len(),
            "fuel": outcome.usage.fuel.to_string(),
            "cpuSeconds": outcome.usage.cpu_seconds,
        });
        self.outcomes
            .insert(&outcome.run.to_string(), &text.to_string())?;
        self.done.add(1)?;
        Ok(())
    }

    /// Makes a file of [`MADE`], keeps no output and records that it ran.
    #[app::compute_result]
    pub fn on_make(&mut self, outcome: ComputeOutcome) -> app::Result<()> {
        let mut writer = calimero_sdk::files::create()?;
        writer.write_all(MADE)?;
        writer.finish()?;
        self.outcomes
            .insert(&outcome.run.to_string(), &"made".to_owned())?;
        self.done.add(1)?;
        Ok(())
    }

    /// Receives the outcome of `digestUnkept` and stores no output.
    #[app::compute_result]
    pub fn on_drop(&mut self, _outcome: ComputeOutcome) -> app::Result<()> {
        self.done.add(1)?;
        Ok(())
    }

    /// Starts a `digest` run with no input and records its id, or why it was refused.
    #[app::compute_result]
    pub fn on_then(&mut self, outcome: ComputeOutcome) -> app::Result<()> {
        let started = match compute::start("digest", &(), &[]) {
            Ok(run) => run.to_string(),
            Err(e) => format!("error: {e:?}"),
        };
        self.chained.insert(&outcome.run.to_string(), &started)?;
        Ok(())
    }

    /// Answers the id of the call's byte body and keeps nothing: the file goes after its hold.
    #[app::accepts_body]
    pub fn drop_body(&mut self) -> app::Result<Option<String>> {
        Ok(calimero_sdk::files::body().map(|blob| blob.id()))
    }

    /// Logs an entry that changes nothing else.
    pub fn ping(&mut self) -> app::Result<()> {
        self.pings.add(1)?;
        Ok(())
    }

    /// The outcome recorded for `run`, as JSON text, if its result method ran.
    #[app::view]
    pub fn outcome(&self, run: RunId) -> app::Result<Option<String>> {
        Ok(self.outcomes.get(&run.to_string())?)
    }

    /// What `onThen` recorded for the finished run `run`.
    #[app::view]
    pub fn chained(&self, run: RunId) -> app::Result<Option<String>> {
        Ok(self.chained.get(&run.to_string())?)
    }

    /// How many outcomes `onDone` has received.
    #[app::view]
    pub fn done(&self) -> app::Result<u64> {
        Ok(self.done.get()?)
    }
}

fn digest_inputs() -> app::Result<Vec<String>> {
    let inputs = compute::inputs();
    let mut writer = calimero_sdk::files::create()?;
    let mut hashes = Vec::new();
    for (i, id) in inputs.iter().enumerate() {
        let mut reader = calimero_sdk::files::open(id)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; PIECE];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            let key = env::random_bytes(n);
            let out: Vec<u8> = buf[..n].iter().zip(&key).map(|(b, k)| b ^ k).collect();
            writer.write_all(&out)?;
        }
        hashes.push(hex(&hash.finalize()));
        compute::progress(percent(i + 1, inputs.len()), "hashing");
    }
    writer.finish()?;
    Ok(hashes)
}

fn percent(done: usize, total: usize) -> u8 {
    u8::try_from(done * 100 / total.max(1)).unwrap_or(100)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
