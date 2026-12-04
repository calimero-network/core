//! Jobs an app submits from a logged run: a pipeline its runner drives in sealed job nodes, under
//! the budget the caller stated ([jobs](https://calimero-network.github.io/core/protocol/compute-actions/#jobs)).
//! The host core checks a submit and records it; the node applies it and keeps the record.

use std::collections::BTreeMap;

use crate::abi::ComputeCaps;

pub const MAX_OPEN_JOBS: usize = 256; // open jobs of one app, a bound on its state
pub const MAX_OPEN_JOBS_PER_ACCOUNT: usize = 4; // open jobs one account submitted in an app
pub const MAX_JOB_ID_BYTES: usize = 64; // a job id has no `.` or `/`, which its runs' ids use
pub const MAX_JOB_INPUTS: usize = 1_024; // files a submit names beside its yaml
pub const MAX_RUNNER_BYTES: usize = 256; // a runner names a compute method (a package later)
pub const MAX_JOB_METHODS: usize = 256; // compute methods a job records the caps of

/// The soft errors of `jobs.submit` and `jobs.status`, fixed so every engine and SDK matches the
/// same strings.
pub const MAX_USAGE_REQUIRED: &str = "MAX_USAGE_REQUIRED";
pub const BAD_MAX_USAGE: &str = "BAD_MAX_USAGE";
pub const TOO_MANY_JOBS: &str = "TOO_MANY_JOBS";
pub const NOT_IN_RESULT_METHOD: &str = "NOT_IN_RESULT_METHOD";
pub const ONE_JOB_PER_CALL: &str = "ONE_JOB_PER_CALL";
pub const JOB_SUBMITTER_UNKNOWN: &str = "JOB_SUBMITTER_UNKNOWN";
pub const BAD_RUNNER: &str = "BAD_RUNNER";
pub const TOO_MANY_JOB_INPUTS: &str = "TOO_MANY_JOB_INPUTS";
pub const JOB_FILE_MISSING: &str = "JOB_FILE_MISSING";
pub const JOB_FILE_SCOPED: &str = "JOB_FILE_SCOPED";
pub const JOB_INPUT_TWICE: &str = "JOB_INPUT_TWICE";
pub const TOO_MANY_COMPUTE_METHODS: &str = "TOO_MANY_COMPUTE_METHODS";
pub const NO_SUCH_JOB: &str = "NO_SUCH_JOB";
pub const JOB_RECORDS_UNREADABLE: &str = "job records are unreadable";

/// Fuel and the job nodes' own wall time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Units {
    pub fuel: u64,
    pub wall_ms: u64,
}

/// What a submit names, fixed for the job's whole life.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Submission {
    /// A compute method of the app's compute component; `<package>@<hash>:<method>` is reserved.
    pub runner: String,
    pub yaml: String,
    pub inputs: Vec<String>,
    pub max_usage: Option<Units>,
}

/// A change a logged run made to the app's jobs; it reaches the outcome only if the run ends `Ok`.
/// `methods` are the compute methods of the component the job pins, with their caps: apply has no
/// ABI, and grants the job's runs from these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobChange {
    Submit {
        job: String,
        submission: Submission,
        methods: BTreeMap<String, ComputeCaps>,
    },
}

/// Where a job is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Running,
    Finished,
    Failed,
    Cancelled,
}

/// What `jobs.status` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobStatus {
    pub state: JobState,
    pub used: Units,
    pub delivered: u32,
}

/// The app's open jobs: all of them, and those the asking caller's account submitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenJobs {
    pub all: usize,
    pub by_account: usize,
}

/// The compute method `runner` names, while it names one of the app's own: the package form
/// `<package>@<hash>:<method>` names none yet.
#[must_use]
pub fn runner_method(runner: &str) -> Option<&str> {
    (!runner.is_empty() && runner.len() <= MAX_RUNNER_BYTES && !runner.contains([':', '@']))
        .then_some(runner)
}
