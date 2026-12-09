//! Jobs an app submits from a logged run: a pipeline its runner drives in sealed job nodes, under
//! the budget the caller stated ([jobs](https://calimero-network.github.io/core/protocol/compute-actions/#jobs)).
//! The host core checks a submit and records it; the node applies it and keeps the record.

use std::collections::BTreeMap;

use crate::abi::ComputeCaps;

pub const MAX_OPEN_JOBS: usize = 256; // open jobs of one app, a bound on its state
pub const MAX_OPEN_JOBS_PER_ACCOUNT: usize = 4; // open jobs one account submitted in an app
pub const MAX_KEPT_JOBS_PER_SUBMITTER: usize = 20_000; // ended jobs one account keeps for their receipts, a bound on the app's state
pub const MAX_JOB_ENDINGS_PER_CALL: usize = 64; // cancels and releases one call records
pub const MAX_JOB_ID_BYTES: usize = 64; // a job id has no `.` or `/`, which its runs' ids use
pub const MAX_JOB_INPUTS: usize = 1_024; // files a submit names beside its yaml
pub const MAX_MODULE_REF_BYTES: usize = 256; // a runner or a step's method, as written
pub const MAX_JOB_METHODS: usize = 256; // compute methods a job records the caps of, per module
pub const MAX_JOB_MODULES: usize = 16; // packages one job pins

/// The soft errors of `jobs.submit`, `jobs.status`, `jobs.cancel` `jobs.release` and `jobs.resume`, fixed so every engine and SDK matches the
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
pub const MODULE_NOT_ALLOWED: &str = "MODULE_NOT_ALLOWED";
pub const MODULE_UNAVAILABLE: &str = "MODULE_UNAVAILABLE";
pub const NO_SUCH_JOB: &str = "NO_SUCH_JOB";
pub const NOT_THE_SUBMITTER: &str = "NOT_THE_SUBMITTER";
pub const JOB_ENDED: &str = "JOB_ENDED";
pub const TOO_MANY_JOB_ENDINGS: &str = "TOO_MANY_JOB_ENDINGS"; // a call past its cancels and releases
pub const JOB_RUNNING: &str = "JOB_RUNNING"; // `jobs.release` of a job that has not ended
pub const JOB_NOT_RESUMABLE: &str = "JOB_NOT_RESUMABLE"; // `jobs.resume` of a job running, finished or resumed already
pub const INPUTS_RELEASED: &str = "INPUTS_RELEASED"; // `jobs.resume` of a job whose files were released
pub const RELEASE_CHANGED: &str = "RELEASE_CHANGED"; // `jobs.resume` of a job submitted under another release of the app
pub const RECEIPT_VIEW_ONLY: &str = "RECEIPT_VIEW_ONLY"; // `jobs.receipt` outside a view
pub const REASON_VIEW_ONLY: &str = "REASON_VIEW_ONLY"; // `jobs.reason` outside a view
pub const RECEIPT_TOO_LARGE: &str = "RECEIPT_TOO_LARGE"; // more runs or bytes than one receipt carries
pub const MAX_RECEIPT_BYTES: usize = 4 << 20; // size of a receipt's JSON; a refusal is charged for it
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
    /// A compute method: `<method>` of the app's own compute component, or
    /// `<package>@<version>:<method>` of an installed package, by exact version.
    pub runner: String,
    pub yaml: String,
    pub inputs: Vec<String>,
    pub max_usage: Option<Units>,
}

/// A change a logged run made to the app's jobs; it reaches the outcome only if the run ends `Ok`.
/// `methods` are the compute methods of the app's own component, with their caps: apply has no
/// ABI, and grants the job's runs from these. `modules` holds the runner's package, when it names one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobChange {
    Submit {
        job: String,
        submission: Submission,
        methods: BTreeMap<String, ComputeCaps>,
        modules: Vec<JobModule>,
    },
    /// The submitter cancels its running job.
    Cancel { job: String },
    /// The submitter lets go of its ended job's held files and state.
    Release { job: String },
    /// The submitter, or the app's owner (`by_owner`), resumes its failed or cancelled job `of` as
    /// the new job `job`, under the budget the caller stated lowered by `max_usage`.
    Resume {
        job: String,
        of: String,
        max_usage: Option<Units>,
        by_owner: bool,
    },
}

/// A package release a job pins for its life: its compute component and that component's methods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobModule {
    pub package: String,
    pub version: String,
    /// The compute component, as a bundle hash.
    pub compute: String,
    pub methods: BTreeMap<String, ComputeCaps>,
    /// Allowed only because the submitter belongs to an organization the release was installed for.
    pub by_org: bool,
}

/// A compute method as a runner or a step names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleRef<'a> {
    /// A method of the app's own compute component.
    Own(&'a str),
    Package {
        package: &'a str,
        version: &'a str,
        method: &'a str,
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobStatus {
    pub state: JobState,
    pub used: Units,
    pub delivered: u32,
    /// The account that submitted it: the host's alone, never app code's to read.
    pub submitter: Option<String>,
    /// Its files were released, so it can no longer be resumed: the host's alone.
    pub released: bool,
    /// It was resumed already, so its files moved to that job: the host's alone.
    pub resumed: bool,
    /// The runs and kept outputs a resume of it reads and copies: the host's alone.
    pub inherits: u32,
    /// The app release it was submitted under, which a resume keeps: the host's alone.
    pub release: String,
    /// Its runner, which a resume judges again for its caller: the host's alone.
    pub runner: String,
    /// Why it failed or was cancelled: a node code or the runner's own reason.
    pub reason: Option<String>,
}

/// The app's open jobs: all of them, and those the asking caller's account submitted, and its kept ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenJobs {
    pub all: usize,
    pub by_account: usize,
    /// Ended jobs the app still keeps for their receipts.
    pub kept: usize,
}

/// What `reference` names: `<method>`, or `<package>@<version>:<method>` with an exact semver
/// version (so a 64-hex-digit hash form stays free to add). A name holding `:`, `@` or `/` is none.
#[must_use]
pub fn module_ref(reference: &str) -> Option<ModuleRef<'_>> {
    let bare = |s: &str| !s.is_empty() && !s.contains([':', '@', '/']);
    if reference.len() > MAX_MODULE_REF_BYTES {
        return None;
    }
    let Some((release, method)) = reference.split_once(':') else {
        return bare(reference).then_some(ModuleRef::Own(reference));
    };
    let (package, version) = release.split_once('@')?;
    let exact = semver::Version::parse(version).is_ok_and(|v| v.to_string() == version);
    (bare(package) && bare(method) && exact).then_some(ModuleRef::Package {
        package,
        version,
        method,
    })
}
