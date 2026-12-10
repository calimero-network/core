//! Jobs in a component app's state: a pipeline a runner method drives in sealed job nodes, under
//! the budget its caller stated ([jobs](https://calimero-network.github.io/core/protocol/compute-actions/#jobs)).
//!
//! A job is submitted by a logged run's outcome (`Outcome::job_changes`). Apply judges every
//! submit again: the submitter is the caller the entry records, never a field of the change, so a
//! leader cannot name another; the `methods` and module pins the leader records are
//! trusted as its compute starts are, and apply checks only their shape and that a pin is new.

use std::collections::{BTreeMap, BTreeSet};

use calimero_app_host as host;
use calimero_collections::encoding::key::KeyPart;
use calimero_log::StateTx;
use serde::{Deserialize, Serialize};

use super::blobs::BlobRecord;
use super::budget::{Budget, Units};
use super::job_receipts::drop_some;
use super::job_ticks::{
    APP_TRANSFERRED, BAD_COMMANDS, EXPIRED, JOB_KEEP_MS, JOB_RELEASE_STEP, JOB_SLIM_ROWS,
    MAX_INHERITED_OUTPUTS, MAX_INHERITED_STEPS, MAX_JOB_LIFE_MS,
};
use super::runs::{RunCaps, RunInputRef};
use super::tables::AppTables;
use crate::app::AppMachine;
use crate::system::{SystemState, Visibility};
use crate::types::{AppRecord, Caller, Org, OrgId};

/// Where a job is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Running,
    Finished,
    Failed,
    Cancelled,
}

/// The record of one job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    /// Who submitted it, as the submitting entry recorded its caller.
    pub principal: Caller,
    /// The app a person's call came through, when another app submitted it as them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub created_ts_ms: u64,
    /// When a sweep ends it `EXPIRED` if it is still running: `MAX_JOB_LIFE_MS` after submit.
    #[serde(default)]
    pub expires_ms: u64,
    pub state: JobState,
    /// The budget its caller stated, lowered by the submission.
    pub budget: Budget,
    /// The compute component its runs execute, fixed at submit so an upgrade moves none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_bundle: Option<String>,
    pub runner: String,
    /// The job's own copies of the files it was submitted with.
    pub yaml: RunInputRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<RunInputRef>,
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub delivered: u32,
    /// The package release the app ran when it was submitted, as the leader named it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub release: String,
    /// The app's owner when it was submitted, as the leader named it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// The compute methods of the app's own component, with their caps.
    pub methods: BTreeMap<String, RunCaps>,
    /// How many packages it pinned, each in `jobPins` at the release first pinned for its life.
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub pin_count: u32,
    /// The next tick's number.
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub ticks: u32,
    /// Runs started for it, ticks and steps (at most `MAX_JOB_RUNS`).
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub runs: u32,
    /// Steps of the last tick not yet ended; the next tick starts when none is left.
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub open_steps: u32,
    /// What the budget keeps for the next tick while the last tick's steps run: the runner's caps.
    #[serde(default, skip_serializing_if = "Units::is_zero")]
    pub reserve: Units,
    /// The runner's state, one of its last tick's outputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_file: Option<RunInputRef>,
    /// How many files the runner delivered, each in `jobDeliveries`, queued for the submitter.
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub delivery_count: u32,
    /// Deliveries dead-lettered: with `delivered`, how many of `delivery_count` have ended.
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub dead_deliveries: u32,
    /// The distinct codes its dead-lettered deliveries ended with, sorted: dead letters age out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dead_codes: Vec<String>,
    /// Where its final delivery is: none for a job that owes none, and once it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_delivery: Option<FinalDelivery>,
    /// Why it failed: a node code, or the runner's own reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When a sweep drops the slimmed row and its receipt rows: `JOB_KEEP_MS` after it slimmed.
    /// Zero until it slims.
    #[serde(default, skip_serializing_if = "super::is_zero")]
    pub slim_until_ms: u64,
    /// Its files are freed or being freed (its submitter released it, its keep ran out, or it was
    /// resumed): it can no longer be resumed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub released: bool,
    /// When it ended, from which its files and receipt are kept `JOB_KEEP_MS`.
    #[serde(default, skip_serializing_if = "super::is_zero")]
    pub ended_ms: u64,
    /// Output ids its step rows keep, at most `MAX_JOB_KEPT_OUTPUTS`.
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub kept_outputs: u32,
    /// The ended job it resumed, whose done steps it inherited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
    /// The job that resumed it: a job is resumed once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_by: Option<String>,
    /// A resumed job's first tick, whose args name the steps it inherited.
    #[serde(default, skip_serializing_if = "super::is_zero_u32")]
    pub resume_tick: u32,
}

/// Where a job's final delivery is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FinalDelivery {
    /// Not yet queued: the job runs or a file delivery is pending.
    Owed,
    /// Queued in `jobDeliveries`, pending.
    Queued,
}

/// A package release pinned for a job, as the leader resolved it; a refused one names only the
/// release, so the step naming it fails the job `MODULE_NOT_ALLOWED`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobPin {
    pub package: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refused: bool,
    /// Allowed only because the job's submitter belongs to an organization the release was
    /// installed for; the leader judges it again at every tick that names it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_org: bool,
    /// The release's compute component, as a bundle hash.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub compute: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub methods: BTreeMap<String, RunCaps>,
}

impl JobPin {
    /// Whether it names `package@version`.
    #[must_use]
    pub fn names(&self, package: &str, version: &str) -> bool {
        self.package == package && self.version == version
    }

    /// Whether apply may take it: a release the reference grammar accepts, and a bundle hash
    /// with 1 to `MAX_JOB_METHODS` methods, or nothing for a refused one.
    #[must_use]
    pub fn fits(&self) -> bool {
        let reference = format!("{}@{}:m", self.package, self.version);
        let named = matches!(
            host::module_ref(&reference),
            Some(host::ModuleRef::Package { package, version, .. })
                if package == self.package && version == self.version
        );
        let pinned = if self.refused {
            self.compute.is_empty() && self.methods.is_empty()
        } else {
            super::parse_hex32(&self.compute).is_some_and(|h| hex::encode(h) == self.compute)
                && (1..=host::MAX_JOB_METHODS).contains(&self.methods.len())
        };
        named && pinned
    }
}

/// What a job's run of method `reference` runs: the method, its caps and the compute component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub method: String,
    pub caps: RunCaps,
    pub bundle: Option<String>,
}

impl Job {
    /// When a failed or cancelled job's kept files may no longer be resumed; none once released.
    #[must_use]
    pub fn kept_until_ms(&self) -> u64 {
        let ended = matches!(self.state, JobState::Failed | JobState::Cancelled);
        if ended && !self.released {
            self.ended_ms.saturating_add(JOB_KEEP_MS)
        } else {
            u64::MAX
        }
    }

    /// Whether its files are kept for a resume and that keep is over.
    pub fn kept_due(&self, now_ms: u64) -> bool {
        self.kept_until_ms() <= now_ms
    }

    /// Whether it slimmed and its keep time is over.
    pub fn slim_due(&self, now_ms: u64) -> bool {
        self.slim_until_ms != 0 && self.slim_until_ms <= now_ms
    }

    /// What another attempt of its run `run` may hold: a step's leaves the next tick's reserve.
    #[must_use]
    pub fn retry_room(&self, run: &str) -> Units {
        match super::job_ticks::step_of(&self.id, run) {
            Some(_) => self.budget.left().minus(self.reserve),
            None => self.budget.left(),
        }
    }

    /// Whether the job's runner is `package@version`'s module.
    #[must_use]
    pub fn runs_module(&self, package: &str, version: &str) -> bool {
        matches!(
            host::module_ref(&self.runner),
            Some(host::ModuleRef::Package { package: p, version: v, .. }) if p == package && v == version
        )
    }

    /// What `reference` runs for this job: a method of the app's own component, or of a package
    /// among `pins`, the job's and a tick's new ones. Err is the code a run of it fails the job with.
    pub fn resolve(&self, reference: &str, pins: &[JobPin]) -> Result<Resolved, &'static str> {
        match host::module_ref(reference) {
            Some(host::ModuleRef::Own(method)) => {
                let caps = *self.methods.get(method).ok_or(BAD_COMMANDS)?;
                Ok(Resolved {
                    method: method.to_owned(),
                    caps,
                    bundle: self.compute_bundle.clone(),
                })
            }
            Some(host::ModuleRef::Package {
                package,
                version,
                method,
            }) => {
                let pin = (pins.iter())
                    .find(|p| p.names(package, version))
                    .ok_or(host::MODULE_UNAVAILABLE)?;
                if pin.refused {
                    return Err(host::MODULE_NOT_ALLOWED);
                }
                let caps = *pin.methods.get(method).ok_or(BAD_COMMANDS)?;
                Ok(Resolved {
                    method: method.to_owned(),
                    caps,
                    bundle: Some(pin.compute.clone()),
                })
            }
            None => Err(BAD_COMMANDS),
        }
    }
}

/// A step a tick's command list starts: `method` as written, `resolved` what it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobStep {
    pub step: String,
    pub run: String,
    pub method: String,
    pub resolved: Resolved,
    pub args: calimero_log::Bytes,
    pub inputs: Vec<RunInputRef>,
    pub fail_fast: Option<String>,
}

/// A step of tick `tick`, by `(job, tick, index)` in `jobSteps`, `index` its place in start order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRow {
    /// The job it belongs to, which the table's `step` index reads.
    pub job: String,
    pub step: String,
    /// The method as the tick wrote it: `<method>` or `<package>@<version>:<method>`.
    #[serde(default)]
    pub method: String,
    /// Its run's id; a step that never started names the run it would have been.
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<StepEnd>,
    /// The fail-fast group its start named: a failed step stops its group's others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_fast: Option<String>,
}

/// How a step ended, as the next tick reads it: a fixed status and code, never a step's text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepEnd {
    pub status: StepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Content ids of the job files it made, in order: none unless it ended done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    Done,
    Failed,
    Cancelled,
}

/// A file the runner delivered, under the name it gave.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    /// None for a job's final delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<RunInputRef>,
    pub name: String,
    /// The entry timestamp it was queued at: retried for [`XCALL_WINDOW_MS`] from it.
    ///
    /// [`XCALL_WINDOW_MS`]: crate::component::xcall::XCALL_WINDOW_MS
    #[serde(default)]
    pub queued_ms: u64,
    /// What a job's final delivery tells: set only on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<DeliveryEnd>,
}

/// How a job ended, as its final delivery carries it, counted when that delivery was queued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryEnd {
    pub state: JobState,
    pub reason: Option<String>,
    pub delivered: u32,
    pub dropped: u32,
    pub dropped_codes: Vec<String>,
}

/// What a submit named, as the outcome carries it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Submission {
    pub runner: String,
    pub yaml: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_usage: Option<Units>,
}

/// A change a logged run made to the app's jobs. `methods` are the app's own component's compute
/// methods, read off its ABI by the leader; `release` the app's package release, which the leader names; `modules` the runner's package pin, when it names one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum JobChange {
    Submit {
        job: String,
        submission: Submission,
        #[serde(default)]
        methods: BTreeMap<String, RunCaps>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        release: String,
        /// The app's owner, which the leader names.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        owner: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modules: Vec<JobPin>,
        /// The bytes of the job's copies the leader charged with the entry ([`copy_bytes`]).
        #[serde(default, skip_serializing_if = "super::is_zero")]
        charged: u64,
    },
    /// The ended job `of` resumed as the new job `job`, under the budget the caller stated lowered
    /// by `max_usage`; `by_owner` is the leader's word that the caller owns the app.
    Resume {
        job: String,
        of: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_usage: Option<Units>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        by_owner: bool,
        /// The release the app runs, as the leader named it; the job resumed must have been
        /// submitted under it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        release: String,
        /// The app's owner, which the leader names; the new job is submitted under it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        owner: String,
    },
    /// The submitter cancels its running job.
    Cancel { job: String },
    /// The submitter lets go of its ended job's held files and state.
    Release { job: String },
}

impl From<host::JobChange> for JobChange {
    fn from(change: host::JobChange) -> Self {
        match change {
            host::JobChange::Submit {
                job,
                submission: s,
                methods,
                modules,
            } => Self::Submit {
                job,
                methods: run_caps(methods),
                charged: 0,
                release: String::new(),
                owner: String::new(),
                modules: (modules.into_iter())
                    .map(|m| JobPin {
                        package: m.package,
                        version: m.version,
                        refused: false,
                        by_org: m.by_org,
                        compute: m.compute,
                        methods: run_caps(m.methods),
                    })
                    .collect(),
                submission: Submission {
                    runner: s.runner,
                    yaml: s.yaml,
                    inputs: s.inputs,
                    max_usage: s.max_usage.map(|u| Units {
                        fuel: u.fuel,
                        wall_ms: u.wall_ms,
                    }),
                },
            },
            host::JobChange::Resume {
                job,
                of,
                max_usage,
                by_owner,
            } => Self::Resume {
                job,
                of,
                max_usage: max_usage.map(|u| Units {
                    fuel: u.fuel,
                    wall_ms: u.wall_ms,
                }),
                by_owner,
                release: String::new(),
                owner: String::new(),
            },
            host::JobChange::Cancel { job } => Self::Cancel { job },
            host::JobChange::Release { job } => Self::Release { job },
        }
    }
}

fn run_caps(methods: BTreeMap<String, host::ComputeCaps>) -> BTreeMap<String, RunCaps> {
    (methods.into_iter())
        .map(|(name, c)| {
            let caps = RunCaps {
                fuel: c.fuel,
                memory_mib: c.memory_mib,
                wall_secs: c.wall_secs,
            };
            (name, caps)
        })
        .collect()
}

/// Who a logged run acted for, as its entry records it.
#[derive(Clone, Copy, Debug)]
pub struct Acting<'a> {
    pub caller: &'a Caller,
    /// The app a person's call came through.
    pub via: Option<&'a str>,
    /// The budget the caller stated (`CallEntry::max_usage`); a timer's or result method's none.
    pub max_usage: Option<Units>,
    /// The run is a compute run's result method.
    pub result_method: bool,
    /// Where the run's entry drew its ids (`id_term`, `id_seq`); none for the platform's runs.
    pub drawn: Option<(u64, u64)>,
}

impl Acting<'static> {
    /// The platform's own runs: timers, `init` and upgrades.
    pub const SYSTEM: Self = Self {
        caller: &Caller::System,
        via: None,
        max_usage: None,
        result_method: false,
        drawn: None,
    };

    /// A compute run's result method.
    pub const RESULT_METHOD: Self = Self {
        caller: &Caller::System,
        via: None,
        max_usage: None,
        result_method: true,
        drawn: None,
    };
}

impl AppMachine {
    /// The record of job `id`.
    #[must_use]
    pub fn job(&self, id: &str) -> Option<Job> {
        self.state.component.tables.jobs().get(id)
    }

    /// The packages job `id` pinned, in package and version order.
    #[must_use]
    pub fn job_pins(&self, id: &str) -> Vec<JobPin> {
        let rows = self.state.component.tables.job_pins();
        rows.under(&[KeyPart::Str(id.to_owned())])
            .into_iter()
            .map(|(_, p)| p)
            .collect()
    }

    /// The files job `id` delivered, in delivery order.
    #[must_use]
    pub fn job_deliveries(&self, id: &str) -> Vec<Delivery> {
        let rows = self.state.component.tables.job_deliveries();
        rows.under(&[KeyPart::Str(id.to_owned())])
            .into_iter()
            .map(|(_, d)| d)
            .collect()
    }

    /// Tick `tick`'s steps of job `id`, in start order.
    #[must_use]
    pub fn job_steps(&self, id: &str, tick: u32) -> Vec<StepRow> {
        let prefix = [KeyPart::Str(id.to_owned()), KeyPart::Int(i128::from(tick))];
        let rows = self.state.component.tables.job_steps().under(&prefix);
        rows.into_iter().map(|(_, row)| row).collect()
    }

    /// Records `pins` as job `job`'s, each for the rest of its life.
    pub(super) fn add_job_pins(&mut self, job: &mut Job, pins: Vec<JobPin>) {
        for pin in pins {
            let key = (job.id.clone(), pin.package.clone(), pin.version.clone());
            let _new = self.state.component.tables.job_pins().insert(key, pin);
            job.pin_count += 1;
        }
    }

    /// Applies the job changes of a run that ended `Ok`; a submit that breaks a rule is dropped.
    pub(super) fn apply_job_changes(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        acting: Acting<'_>,
        changes: &[JobChange],
    ) {
        let mut submitted = false;
        let mut endings: Vec<&JobChange> = Vec::new();
        for change in changes {
            match change {
                // A call submits at most one job; any further submit in the outcome is dropped.
                JobChange::Submit {
                    job,
                    submission,
                    charged,
                    ..
                } if submitted => {
                    let charged = self.submit_charge(submission, *charged);
                    self.refund_job(job, charged);
                }
                JobChange::Submit {
                    job,
                    submission,
                    methods,
                    release,
                    owner,
                    modules,
                    charged,
                } => {
                    submitted = true;
                    let charged = self.submit_charge(submission, *charged);
                    self.submit_job(
                        tx,
                        ts_ms,
                        acting,
                        job,
                        (submission, methods, modules, (release, owner)),
                        charged,
                    );
                }
                JobChange::Resume { .. } if submitted => {}
                JobChange::Resume {
                    job,
                    of,
                    max_usage,
                    by_owner,
                    release,
                    owner,
                } => {
                    submitted = true;
                    let _dropped = self.resume_job(
                        tx,
                        ts_ms,
                        acting,
                        (job, of, (release, owner)),
                        (*max_usage, *by_owner),
                    );
                }
                // The host core records each ending once and at most `MAX_JOB_ENDINGS_PER_CALL`;
                // an entry beyond that is dropped here in the same order.
                JobChange::Cancel { .. } | JobChange::Release { .. }
                    if endings.contains(&change)
                        || endings.len() >= host::MAX_JOB_ENDINGS_PER_CALL => {}
                JobChange::Cancel { job } => {
                    endings.push(change);
                    self.cancel_job(job, acting.caller, ts_ms);
                }
                JobChange::Release { job } => {
                    endings.push(change);
                    self.release_job(job, acting.caller);
                }
            }
        }
    }

    /// Applies one submit; one that breaks a rule is dropped.
    fn submit_job(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        acting: Acting<'_>,
        job: &str,
        (submission, methods, modules, (release, owner)): (
            &Submission,
            &BTreeMap<String, RunCaps>,
            &Vec<JobPin>,
            (&str, &str),
        ),
        charged: u64,
    ) {
        let pinned = !owner.is_empty()
            && methods.len() <= host::MAX_JOB_METHODS
            && runner_pinned(submission, methods, modules);
        let component = &self.state.component;
        let max = submit_budget(
            &component.tables,
            &component.head.open_jobs,
            acting,
            job,
            submission,
        );
        let files = self.submitted_files(submission);
        let (true, Some(max), Some((yaml, inputs))) = (pinned, max, files) else {
            return self.refund_job(job, charged);
        };
        let mut left = charged;
        let yaml = self.job_copy(tx, job, yaml, ts_ms, &mut left);
        let inputs: Vec<RunInputRef> = (inputs.into_iter())
            .map(|input| self.job_copy(tx, job, input, ts_ms, &mut left))
            .collect();
        self.refund_job(job, left);
        self.seal_inputs(job, &yaml, &inputs);
        let mut record = Job {
            id: job.to_owned(),
            principal: acting.caller.clone(),
            via: acting.via.map(str::to_owned),
            created_ts_ms: ts_ms,
            expires_ms: ts_ms.saturating_add(MAX_JOB_LIFE_MS),
            state: JobState::Running,
            budget: Budget::new(max),
            compute_bundle: self.state.component.head.compute_bundle.clone(),
            runner: submission.runner.clone(),
            yaml,
            inputs,
            delivered: 0,
            release: release.to_owned(),
            owner: owner.to_owned(),
            methods: methods.clone(),
            pin_count: 0,
            ticks: 0,
            runs: 0,
            state_file: None,
            open_steps: 0,
            reserve: Units::default(),
            delivery_count: 0,
            dead_deliveries: 0,
            dead_codes: Vec::new(),
            final_delivery: Some(FinalDelivery::Owed),
            kept_outputs: 0,
            reason: None,
            released: false,
            slim_until_ms: 0,
            ended_ms: 0,
            resumed_from: None,
            resumed_by: None,
            resume_tick: 0,
        };
        self.add_job_pins(&mut record, modules.clone());
        let _new = self.state.component.head.open_jobs.insert(job.to_owned());
        self.start_tick(tx, ts_ms, record);
    }

    /// What a submit may refund: the leader states it, so it is never more than its copies cost.
    fn submit_charge(&self, submission: &Submission, charged: u64) -> u64 {
        charged.min(copy_bytes(&self.state.component.blobs.records, submission))
    }

    /// Gives back through the collect queue bytes `job`'s entries were charged and no copy holds.
    pub(super) fn refund_job(&mut self, job: &str, bytes: u64) {
        if bytes > 0 {
            (self.state.component).queue_collect(format!("job-drop:{job}"), Some(bytes));
        }
    }

    /// The submitter's cancel of its running `job`: it ends `cancelled`, its runs are told to
    /// stop, and its pending deliveries still go out. Anyone else's, or an ended job's, is dropped.
    fn cancel_job(&mut self, job: &str, caller: &Caller, ts_ms: u64) {
        let Some(record) = self.state.component.tables.jobs().get(job) else {
            return;
        };
        let submitter = record.principal.account();
        if submitter.is_some() && submitter == caller.account() {
            let _ended = self.cancel_running(job, ts_ms);
        }
    }

    /// The submitter's release of its ended `job`. Anyone else's, a running job's and a repeat
    /// are dropped; the receipt, state and reason stay until the age sweep.
    fn release_job(&mut self, job: &str, caller: &Caller) {
        let Some(mut record) = self.state.component.tables.jobs().get(job) else {
            return;
        };
        let submitter = record.principal.account();
        if submitter.is_none()
            || submitter != caller.account()
            || record.state == JobState::Running
            || record.released
        {
            return;
        }
        record.released = true;
        // A finished job was queued when its deliveries ended; only a kept one waits for this.
        if record.state != JobState::Finished {
            self.release_when_done(&record);
        }
        let _new = self
            .state
            .component
            .tables
            .jobs()
            .insert(job.to_owned(), record);
    }

    /// Starts the ended job `of` again as the new job `job`: its runner, pins and files, its done
    /// steps and their outputs inherited, a fresh budget and life, the caller's. Its submitter or
    /// the app's owner resumes it, once. Err is the code the resume is refused with.
    pub(super) fn resume_job(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        acting: Acting<'_>,
        (job, of, (release, owner)): (&str, &str, (&str, &str)),
        (max_usage, by_owner): (Option<Units>, bool),
    ) -> Result<(), &'static str> {
        let c = &self.state.component;
        let mut old = c.tables.jobs().get(of).ok_or(host::NO_SUCH_JOB)?;
        let submitter = old.principal.account();
        // The app's owner is read off the system directory, so apply takes the leader's word.
        if !by_owner && (submitter.is_none() || submitter != acting.caller.account()) {
            return Err(host::NOT_THE_SUBMITTER);
        }
        if !matches!(old.state, JobState::Failed | JobState::Cancelled) || old.resumed_by.is_some()
        {
            return Err(host::JOB_NOT_RESUMABLE);
        }
        let files: Vec<RunInputRef> = std::iter::once(&old.yaml)
            .chain(&old.inputs)
            .cloned()
            .collect();
        if old.released
            || old.ended_ms.saturating_add(JOB_KEEP_MS) <= c.head.last_ts_ms
            || c.tables.job_releasing().get(of).is_some()
            || !self.holds_job_files(of, &files)
            || !copies_listed(&c.tables, &old)
        {
            return Err(host::INPUTS_RELEASED);
        }
        // Its inherited runs are bound to the pins of the release it was submitted under.
        if old.release != release || owner.is_empty() {
            return Err(host::RELEASE_CHANGED);
        }
        let asked = Submission {
            max_usage,
            ..Submission::default()
        };
        let max = submit_budget(&c.tables, &c.head.open_jobs, acting, job, &asked)
            .ok_or(host::TOO_MANY_JOBS)?;
        let rows = self.inheritable(of, MAX_INHERITED_STEPS, MAX_INHERITED_OUTPUTS);
        let mut moved = Vec::with_capacity(files.len());
        for file in files {
            let cid = self.content_id(&file.id).ok_or(host::INPUTS_RELEASED)?;
            let id = self.move_file(tx, (of, job), &cid, ts_ms);
            moved.push(RunInputRef { id, ..file });
        }
        let yaml = moved.remove(0);
        let inputs = moved;
        let kept = self.inherit_rows(tx, (of, job), rows, ts_ms);
        self.seal_inputs(job, &yaml, &inputs);
        let pins = self.job_pins(of);
        let first = old.ticks.saturating_add(1);
        let mut record = Job {
            id: job.to_owned(),
            principal: acting.caller.clone(),
            via: acting.via.map(str::to_owned),
            created_ts_ms: ts_ms,
            expires_ms: ts_ms.saturating_add(MAX_JOB_LIFE_MS),
            state: JobState::Running,
            budget: Budget::new(max),
            compute_bundle: old.compute_bundle.clone(),
            runner: old.runner.clone(),
            yaml,
            inputs,
            delivered: 0,
            release: old.release.clone(),
            owner: owner.to_owned(),
            methods: old.methods.clone(),
            pin_count: 0,
            ticks: first,
            runs: kept.0,
            open_steps: 0,
            reserve: Units::default(),
            state_file: None,
            delivery_count: 0,
            dead_deliveries: 0,
            reason: None,
            kept_outputs: kept.1,
            released: false,
            slim_until_ms: 0,
            ended_ms: 0,
            resumed_from: Some(of.to_owned()),
            resumed_by: None,
            resume_tick: first,
            dead_codes: Vec::new(),
            final_delivery: Some(FinalDelivery::Owed),
        };
        self.add_job_pins(&mut record, pins);
        old.resumed_by = Some(job.to_owned());
        old.released = true;
        self.release_when_done(&old);
        let _new = self
            .state
            .component
            .tables
            .jobs()
            .insert(of.to_owned(), old);
        let _new = self.state.component.head.open_jobs.insert(job.to_owned());
        self.start_tick(tx, ts_ms, record);
        Ok(())
    }

    /// `of`'s done steps whose outputs it still holds, in start order, up to the first that would
    /// pass `max_steps` steps or `max_outputs` outputs.
    #[must_use]
    pub fn inheritable(
        &self,
        of: &str,
        max_steps: usize,
        max_outputs: usize,
    ) -> Vec<((String, u32, u32), StepRow)> {
        let tables = &self.state.component.tables;
        let listed = tables.job_files();
        let held = |cid: &String| {
            self.job_file(of, cid).is_some() && listed.get(&job_file_id(of, cid)).is_some()
        };
        let (mut out, mut outputs) = (Vec::new(), 0);
        for (key, row) in tables.job_steps().under(&[KeyPart::Str(of.to_owned())]) {
            let Some(end) = row.end.as_ref().filter(|e| e.status == StepStatus::Done) else {
                continue;
            };
            if !end.outputs.iter().all(held) {
                continue;
            }
            outputs += end.outputs.len();
            if out.len() == max_steps || outputs > max_outputs {
                break;
            }
            out.push((key, row));
        }
        out
    }

    /// Copies `rows` of `of` to `job` under their own keys, with their outputs, run proofs and the
    /// attestations those name: the runs and outputs `job` starts with.
    fn inherit_rows(
        &mut self,
        tx: &mut StateTx<'_>,
        (of, job): (&str, &str),
        rows: Vec<((String, u32, u32), StepRow)>,
        ts_ms: u64,
    ) -> (u32, u32) {
        let (mut runs, mut outputs) = (0u32, 0u32);
        for ((_, tick, index), row) in rows {
            for cid in row.end.iter().flat_map(|e| e.outputs.iter()) {
                let _id = self.move_file(tx, (of, job), cid, ts_ms);
                outputs += 1;
            }
            let tables = &self.state.component.tables;
            let proof = tables
                .job_receipt_proofs()
                .get(&(of.to_owned(), row.run.clone()));
            if let Some(proof) = proof {
                let key = proof.job_key.clone();
                let _new =
                    (tables.job_receipt_proofs()).insert((job.to_owned(), row.run.clone()), proof);
                let doc = key.and_then(|k| {
                    Some((
                        k.clone(),
                        tables.job_receipt_keys().get(&(of.to_owned(), k))?,
                    ))
                });
                if let Some((k, doc)) = doc {
                    let _new = tables.job_receipt_keys().insert((job.to_owned(), k), doc);
                }
            }
            let row = StepRow {
                job: job.to_owned(),
                fail_fast: None,
                ..row
            };
            let _new = (tables.job_steps()).insert((job.to_owned(), tick, index), row);
            runs += 1;
        }
        (runs, outputs)
    }

    /// The content id of file `id`, none when its record is gone.
    fn content_id(&self, id: &str) -> Option<String> {
        let record = self
            .state
            .component
            .blobs
            .records
            .get(&super::parse_hex32(id)?)?;
        record.file.content_id()
    }

    /// Moves `of`'s file of content `cid` to `job` with its charge: the new record keeps the old
    /// one's, and the old one gives nothing back when it goes. The new file's id.
    fn move_file(
        &mut self,
        tx: &mut StateTx<'_>,
        (of, job): (&str, &str),
        cid: &str,
        ts_ms: u64,
    ) -> String {
        let id = job_file_id(job, cid);
        let (Some(from), Some(key)) = (
            super::parse_hex32(&job_file_id(of, cid)),
            super::parse_hex32(&id),
        ) else {
            return id;
        };
        let blobs = &mut self.state.component.blobs;
        let Some(file) = blobs.records.get(&from).cloned() else {
            return id;
        };
        if blobs.add_job_file(tx, key, file, ts_ms) {
            blobs.waive_charge(tx, &from);
            self.pin_files(tx, [&id], 1, ts_ms);
            let _new = (self.state.component.tables.job_files()).insert(id.clone(), job.to_owned());
        }
        id
    }

    /// Whether an open job's life ended by `now_ms`, which makes a sweep due.
    #[must_use]
    pub fn job_expiry_due(&self, now_ms: u64) -> bool {
        let jobs = self.state.component.tables.jobs();
        (self.state.component.head.open_jobs.iter())
            .any(|id| jobs.get(id).is_some_and(|j| j.expires_ms <= now_ms))
    }

    /// Ends `EXPIRED` each open job whose life ended by `now_ms`; its runs are told to stop.
    pub(super) fn expire_jobs(&mut self, now_ms: u64) {
        let jobs = self.state.component.tables.jobs();
        let due: Vec<Job> = (self.state.component.head.open_jobs.iter())
            .filter_map(|id| jobs.get(id))
            .filter(|j| j.expires_ms <= now_ms)
            .collect();
        for job in due {
            self.end_job(job, JobState::Failed, Some(EXPIRED), now_ms);
        }
    }

    /// Queues ended `job`'s files for release once none of its deliveries is left pending. A
    /// failed or cancelled one keeps them for a resume until it is released or `JOB_KEEP_MS` after
    /// it ended, in `kept_files`.
    pub(super) fn release_when_done(&mut self, job: &Job) {
        let ended = job.delivered + job.dead_deliveries >= job.delivery_count
            && job.final_delivery.is_none();
        if job.state == JobState::Running || !ended {
            return;
        }
        let keeps = matches!(job.state, JobState::Failed | JobState::Cancelled) && !job.released;
        if !keeps {
            let at = self.state.component.head.last_ts_ms;
            let _new = (self.state.component.tables.job_releasing()).insert(job.id.clone(), at);
        }
    }

    /// Whether an ended job is queued for release.
    pub(super) fn has_releasing(&self) -> bool {
        let queue = self.state.component.tables.job_releasing();
        !queue.first_n("queued", &[], 1).is_empty()
    }

    /// Releases the files of each kept job whose keep ran out by `now_ms`, `left` of them at most:
    /// it can no longer be resumed.
    fn end_kept_files(&mut self, now_ms: u64, left: &mut usize) {
        // Queued a tick before this pass, which takes only jobs queued earlier than it.
        let queued_at = now_ms.saturating_sub(1);
        let tables = &self.state.component.tables;
        while *left > 0 {
            let Some((id, mut job)) = tables.jobs().first("kept", &[]) else {
                return;
            };
            if job.kept_until_ms() > now_ms {
                return;
            }
            *left -= 1;
            job.released = true;
            let _new = tables.jobs().insert(id.clone(), job);
            let _new = tables.job_releasing().insert(id, queued_at);
        }
    }

    /// Releases the queued jobs' rows, [`JOB_RELEASE_STEP`] at most, each slimmed job counted as
    /// [`JOB_SLIM_ROWS`] more: each job's ended runs, then (none left) its files, each unpinned, then its steps and
    /// pins, then its row slimmed to keep `JOB_KEEP_MS`. Slimmed rows whose time came go too.
    pub(super) fn release_jobs(&mut self, tx: &mut StateTx<'_>, now_ms: u64) {
        let mut left = JOB_RELEASE_STEP;
        self.end_kept_files(now_ms, &mut left);
        // A page of the queue at a time, the longest waiting first; a job passed over is stamped
        // `now_ms`, which ends the pass at the first one stamped so. Each job read costs a row.
        let page = u32::try_from(left / JOB_SLIM_ROWS + 1).unwrap_or(u32::MAX);
        while left > 0 {
            let queue = self.state.component.tables.job_releasing();
            let queued: Vec<String> = (queue.first_n("queued", &[], page).into_iter())
                .take_while(|(_, at)| *at < now_ms)
                .map(|(job, _)| job)
                .collect();
            if queued.is_empty() {
                break;
            }
            for job in queued {
                if left == 0 {
                    break;
                }
                if self.release_some(tx, &job, &mut left, now_ms) && self.slim_some(&job, &mut left)
                {
                    self.slim_job(&job, now_ms);
                    left = left.saturating_sub(JOB_SLIM_ROWS);
                } else {
                    let _new = (self.state.component.tables.job_releasing()).insert(job, now_ms);
                }
            }
        }
        while left > 0 {
            let due = self.state.component.tables.jobs().first("slim", &[]);
            let Some((id, job)) = due.filter(|(_, j)| j.slim_due(now_ms)) else {
                break;
            };
            if self.drop_receipt_rows(&id, &mut left) {
                let _gone = self.state.component.tables.jobs().remove(&id);
                self.count_kept(&job, false);
            }
        }
    }

    /// Counts `job` among its submitter's kept jobs, or off them.
    fn count_kept(&mut self, job: &Job, kept: bool) {
        let Some(account) = job.principal.account() else {
            return;
        };
        let mut rows = self.state.component.tables.kept_jobs();
        let n = rows.get(account).unwrap_or(0);
        match (kept, n) {
            (true, _) => drop(rows.insert(account.to_owned(), n.saturating_add(1))),
            (false, 0 | 1) => drop(rows.remove(account)),
            (false, _) => drop(rows.insert(account.to_owned(), n - 1)),
        };
    }

    /// Releases up to `left` of `job`'s rows, counting them off: whether none is left.
    fn release_some(
        &mut self,
        tx: &mut StateTx<'_>,
        job: &str,
        left: &mut usize,
        now_ms: u64,
    ) -> bool {
        let at = [KeyPart::Str(job.to_owned())];
        let mut runs = self.state.component.tables.job_runs();
        let read = runs.first_n("job", &at, step_of(*left));
        *left -= read.len();
        let mut active = false;
        for (run, record) in &read {
            active |= record.state.is_active();
            if !record.state.is_active() {
                let _gone = runs.remove(run);
            }
        }
        if active || *left == 0 {
            return false;
        }
        let mut files = self.state.component.tables.job_files();
        let read = files.first_n("job", &at, step_of(*left));
        *left -= read.len();
        for (id, _) in &read {
            let _gone = files.remove(id);
        }
        self.pin_files(tx, read.iter().map(|(id, _)| id), -1, now_ms);
        if *left == 0 {
            return false;
        }
        let mut keys = Vec::new();
        let room = *left;
        let steps = self.state.component.tables.job_steps();
        steps.under_while(&at, |key, _| {
            keys.push(key);
            keys.len() < room
        });
        *left -= keys.len();
        let mut steps = self.state.component.tables.job_steps();
        for key in &keys {
            let _gone = steps.remove(key);
        }
        *left > 0
    }

    /// Drops up to `left` of `job`'s steps and clears its pins' methods, counting each row off:
    /// whether none is left, so the row may be slimmed.
    fn slim_some(&mut self, job: &str, left: &mut usize) -> bool {
        let tables = &self.state.component.tables;
        let at = [KeyPart::Str(job.to_owned())];
        if !drop_some(&mut tables.job_steps(), &at, left) {
            return false;
        }
        let mut pins = tables.job_pins();
        let todo: Vec<_> = (pins.under(&at).into_iter())
            .filter(|(_, pin)| !pin.methods.is_empty())
            .collect();
        let n = todo.len().min(*left);
        for (key, mut pin) in todo.iter().take(n).cloned() {
            pin.methods.clear();
            let _new = pins.insert(key, pin);
        }
        *left -= n;
        n == todo.len()
    }

    /// Slims `job`'s row, its steps and pins gone: it keeps `JOB_KEEP_MS`, counted among its
    /// submitter's kept jobs.
    fn slim_job(&mut self, job: &str, now_ms: u64) {
        let c = &mut self.state.component;
        let _was = c.tables.job_releasing().remove(job);
        let Some(mut record) = c.tables.jobs().get(job) else {
            return;
        };
        record.methods.clear();
        record.inputs.clear();
        record.state_file = None;
        record.slim_until_ms = record
            .ended_ms
            .saturating_add(JOB_KEEP_MS)
            .max(now_ms)
            .max(1);
        let _new = c.tables.jobs().insert(job.to_owned(), record.clone());
        self.count_kept(&record, true);
    }

    /// Ends running `job` cancelled; the cancel route's owner check is the API's. Refused with
    /// the code a caller is told.
    pub(super) fn cancel_running(&mut self, job: &str, ts_ms: u64) -> Result<(), &'static str> {
        let record = (self.state.component.tables.jobs().get(job)).ok_or(host::NO_SUCH_JOB)?;
        if record.state != JobState::Running {
            return Err(host::JOB_ENDED);
        }
        self.end_job(record, JobState::Cancelled, None, ts_ms);
        Ok(())
    }

    /// Ends cancelled `APP_TRANSFERRED` each running job submitted under an owner other than
    /// `owner`, the app's new one; its active runs are told to stop.
    pub(super) fn end_jobs_of_other_owners(&mut self, owner: &str, ts_ms: u64) {
        let open: Vec<String> = (self.state.component.head.open_jobs.iter().cloned()).collect();
        for id in open {
            let record = self.state.component.tables.jobs().get(&id);
            if let Some(job) = record.filter(|j| j.state == JobState::Running && j.owner != owner) {
                self.end_job(job, JobState::Cancelled, Some(APP_TRANSFERRED), ts_ms);
            }
        }
    }

    /// Whether `job` took its submit's owner, `named` by an attempt of one of its runs; if it did
    /// not (an attempt naming no owner included), the job ends `APP_TRANSFERRED`.
    pub(super) fn job_keeps_owner(&mut self, job: &str, named: &str, ts_ms: u64) -> bool {
        let Some(record) = self.state.component.tables.jobs().get(job) else {
            return true;
        };
        if !named.is_empty() && record.owner == named {
            return true;
        }
        if record.state == JobState::Running {
            self.end_job(record, JobState::Cancelled, Some(APP_TRANSFERRED), ts_ms);
        }
        false
    }

    /// The refs of a submit's yaml and inputs: each a file the app holds, not a log, that may
    /// leave and goes with no run's scope; each input named once and at most `MAX_JOB_INPUTS`.
    /// None drops the submit.
    fn submitted_files(&self, s: &Submission) -> Option<(RunInputRef, Vec<RunInputRef>)> {
        let mut seen = BTreeSet::new();
        let fits =
            s.inputs.len() <= host::MAX_JOB_INPUTS && s.inputs.iter().all(|i| seen.insert(i));
        let blobs = &self.state.component.blobs.records;
        let leaves = |id: &String| {
            (super::parse_hex32(id))
                .is_some_and(|raw| blobs.get(&raw).is_some_and(|r| r.file.leaves()))
        };
        if !fits || !std::iter::once(&s.yaml).chain(&s.inputs).all(leaves) {
            return None;
        }
        let mut refs = self.file_refs(std::iter::once(&s.yaml).chain(&s.inputs))?;
        let yaml = refs.remove(0);
        Some((yaml, refs))
    }

    /// The job's own copy of the app's file `input`, under the job's key and pinned while the job
    /// keeps it: the app's file stays the app's, never held or marked for the job.
    fn job_copy(
        &mut self,
        tx: &mut StateTx<'_>,
        job: &str,
        input: RunInputRef,
        ts_ms: u64,
        charged: &mut u64,
    ) -> RunInputRef {
        let blobs = &self.state.component.blobs;
        let file = (super::parse_hex32(&input.id)).and_then(|raw| blobs.records.get(&raw).cloned());
        let id = self.copy_file(tx, job, &input.id, file, ts_ms, charged);
        RunInputRef { id, ..input }
    }

    /// Records `file` as the job's file of content `cid` and pins it; the job file's id.
    fn copy_file(
        &mut self,
        tx: &mut StateTx<'_>,
        job: &str,
        cid: &str,
        file: Option<BlobRecord>,
        ts_ms: u64,
        charged: &mut u64,
    ) -> String {
        let id = job_file_id(job, cid);
        let blobs = &mut self.state.component.blobs;
        let added = match (file, super::parse_hex32(&id)) {
            (Some(mut file), Some(key)) => {
                let paid = *charged >= file.size;
                file.uncharged = !paid;
                let added = blobs.add_job_file(tx, key, file.clone(), ts_ms);
                if added && paid {
                    *charged -= file.size;
                }
                added
            }
            _ => false,
        };
        if added {
            self.pin_files(tx, [&id], 1, ts_ms);
            let _new = (self.state.component.tables.job_files()).insert(id.clone(), job.to_owned());
        }
        id
    }
}

/// How many ended jobs `account` keeps rows of.
pub(super) fn kept_by(tables: &AppTables, account: &str) -> usize {
    tables.kept_jobs().get(account).map_or(0, |n| n as usize)
}

/// Whether every copy of `job` is still listed as its file: a release unlists them as it unpins.
pub(super) fn copies_listed(tables: &AppTables, job: &Job) -> bool {
    let files = tables.job_files();
    (std::iter::once(&job.yaml).chain(&job.inputs)).all(|f| files.get(&f.id).is_some())
}

/// The budget a submit gets: what its caller stated, lowered by the submission. None when it
/// breaks a host core rule, judged again on the entry and the app's records.
fn submit_budget(
    tables: &AppTables,
    open: &BTreeSet<String>,
    acting: Acting<'_>,
    job: &str,
    s: &Submission,
) -> Option<Units> {
    let stated = acting.max_usage?;
    let account = acting.caller.account()?;
    let max = s.max_usage.map_or(stated, |p| p.min(stated));
    let fits = max.fuel > 0
        && max.wall_ms > 0
        && !acting.result_method
        && job_id_fits(job)
        && acting.drawn.is_some_and(|at| drawn_at(job, at))
        && open.len() < host::MAX_OPEN_JOBS
        && kept_by(tables, account) < host::MAX_KEPT_JOBS_PER_SUBMITTER
        && submitted_by(tables, open, account)? < host::MAX_OPEN_JOBS_PER_ACCOUNT
        && !tables.jobs().contains_key(job);
    fits.then_some(max)
}

/// Whether the runner is one of the app's own `methods` and `modules` is empty, or `modules` pins
/// exactly the runner's package with the runner's method in it.
fn runner_pinned(s: &Submission, methods: &BTreeMap<String, RunCaps>, modules: &[JobPin]) -> bool {
    match (host::module_ref(&s.runner), modules) {
        (Some(host::ModuleRef::Own(method)), []) => methods.contains_key(method),
        (
            Some(host::ModuleRef::Package {
                package,
                version,
                method,
            }),
            [pin],
        ) => {
            pin.fits()
                && !pin.refused
                && pin.names(package, version)
                && pin.methods.contains_key(method)
        }
        _ => false,
    }
}

/// The pin of `package@version` for a job of `app`, from this node's system state: none when no
/// such release ships a compute component with recorded methods; refused unless it is the app's
/// own release or `SystemState::may_pin` allows it for the app's owner, release signer and orgs.
#[must_use]
pub fn pin_for(
    s: &SystemState,
    app: &AppRecord,
    submitter: Option<&str>,
    orgs: &BTreeMap<OrgId, Org>,
    package: &str,
    version: &str,
) -> Option<JobPin> {
    let record = s.packages.records.get(package)?;
    let release = record.versions.get(version)?;
    let compute = release.own_compute()?.clone();
    if release.compute_methods.is_empty() {
        return None;
    }
    let own = (app.release.as_ref())
        .and_then(|r| Some((s.packages.records.get(&r.package)?, r)))
        .and_then(|(p, r)| Some((p, p.versions.get(&r.version)?)));
    let signer = own.map_or("", |(p, _)| p.signer_id.as_str());
    let private_for = own
        .map(|(_, v)| v)
        .filter(|v| v.visibility == Some(Visibility::Private))
        .map(|v| &v.orgs);
    let same = own.is_some_and(|(p, v)| p.name == package && v.version == version);
    let mut pin = JobPin {
        package: package.to_owned(),
        version: version.to_owned(),
        refused: true,
        by_org: false,
        compute: String::new(),
        methods: BTreeMap::new(),
    };
    let allowed = same || s.may_pin(record, release, &app.owner, signer, private_for);
    pin.by_org =
        !allowed && submitter.is_some_and(|who| s.installed_for_member(release, who, orgs));
    if allowed || pin.by_org {
        pin.refused = false;
        pin.compute = compute;
        pin.methods = (release.compute_methods.iter())
            .map(|(name, c)| {
                let caps = RunCaps {
                    fuel: c.fuel,
                    memory_mib: c.memory_mib,
                    wall_secs: c.wall_secs,
                };
                (name.clone(), caps)
            })
            .collect();
    }
    Some(pin)
}

/// The pins the leader sends with a tick that names `named`: each package the job has not pinned,
/// within `MAX_JOB_MODULES`, resolved for `submitter`; and a refused pin for each held one that
/// only the submitter's organization allowed and no longer does.
#[must_use]
pub fn leader_pins(
    s: &SystemState,
    app: &AppRecord,
    submitter: Option<&str>,
    orgs: &BTreeMap<OrgId, Org>,
    held: &[JobPin],
    named: &[(String, String)],
) -> Vec<JobPin> {
    let room = host::MAX_JOB_MODULES.saturating_sub(held.len());
    let revoked = held.iter().filter(|h| h.by_org).filter_map(|h| {
        let now = pin_for(s, app, submitter, orgs, &h.package, &h.version);
        let kept = named.iter().all(|(p, v)| !h.names(p, v)) || now.is_some_and(|p| !p.refused);
        (!kept).then(|| JobPin {
            refused: true,
            by_org: false,
            compute: String::new(),
            methods: BTreeMap::new(),
            ..h.clone()
        })
    });
    let new = (named.iter())
        .filter(|(p, v)| !held.iter().any(|x| x.names(p, v)))
        .filter_map(|(p, v)| pin_for(s, app, submitter, orgs, p, v))
        .take(room);
    revoked.chain(new).collect()
}

/// The key of a job's own record of file `id`: never an app file's, so nothing the job does to
/// it reaches the app's file with the same bytes.
#[must_use]
pub fn job_file_id(job: &str, id: &str) -> String {
    hex::encode(calimero_identity::sha256(
        format!("calimero.job-file\0{job}\0{id}").as_bytes(),
    ))
}

/// The bytes of the copies submit `s` makes of the app's files in `records`, each file once: the
/// job's copy is a file of its own, charged though the app holds the content.
#[must_use]
pub fn copy_bytes(records: &super::blobs::Blobs, s: &Submission) -> u64 {
    let ids: BTreeSet<&String> = std::iter::once(&s.yaml).chain(&s.inputs).collect();
    (ids.into_iter())
        .filter_map(|id| records.get(&super::parse_hex32(id)?))
        .fold(0, |sum, r| sum.saturating_add(r.size))
}

/// Whether `id` may name a job: `j`, then at most its byte limit with no `.`, `/` or the mark a
/// job's run ids use.
fn job_id_fits(id: &str) -> bool {
    id.starts_with('j')
        && id.len() <= host::MAX_JOB_ID_BYTES
        && !id.contains(['.', '/', super::job_ticks::JOB_RUN_MARK])
}

/// Whether `job` is `j<term>-<seq>-<n>` at the entry's own (`term`, `seq`): no two entries draw at
/// one, so an id a deleted job had is never submitted again.
fn drawn_at(job: &str, (term, seq): (u64, u64)) -> bool {
    (job.strip_prefix(&format!("j{term}-{seq}-")))
        .is_some_and(|n| n.parse::<u32>().is_ok_and(|v| v.to_string() == n))
}

/// How many of the `open` jobs `account` submitted; none when a record is missing, which the host
/// refuses too.
fn submitted_by(tables: &AppTables, open: &BTreeSet<String>, account: &str) -> Option<usize> {
    let jobs = tables.jobs();
    let mut count = 0;
    for id in open {
        count += usize::from(jobs.get(id)?.principal.account() == Some(account));
    }
    Some(count)
}

impl From<JobState> for host::JobState {
    fn from(state: JobState) -> Self {
        match state {
            JobState::Running => Self::Running,
            JobState::Finished => Self::Finished,
            JobState::Failed => Self::Failed,
            JobState::Cancelled => Self::Cancelled,
        }
    }
}

/// `left` rows as a read's limit.
fn step_of(left: usize) -> u32 {
    u32::try_from(left).unwrap_or(u32::MAX)
}
