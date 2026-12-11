//! Jobs from app code: `jobs.submit` from a logged write, recorded on the outcome and judged again
//! at apply, where the node records the caller as the job's submitter; `jobs.status` from any run.

use std::collections::{BTreeMap, BTreeSet};

use super::HostCore;
use crate::abi::{ComputeCaps, MethodKind};
use crate::fuel::FUEL_STATE_ACCESS;
use crate::jobs::{
    module_ref, JobChange, JobModule, JobState, JobStatus, ModuleRef, Submission, Units,
    BAD_MAX_USAGE, BAD_RUNNER, INPUTS_RELEASED, JOB_ENDED, JOB_FILE_MISSING, JOB_FILE_SCOPED,
    JOB_INPUT_TWICE, JOB_NOT_RESUMABLE, JOB_RECORDS_UNREADABLE, JOB_RUNNING, JOB_SUBMITTER_UNKNOWN,
    MAX_JOB_ENDINGS_PER_CALL, MAX_JOB_INPUTS, MAX_JOB_METHODS, MAX_KEPT_JOBS_PER_SUBMITTER,
    MAX_OPEN_JOBS, MAX_OPEN_JOBS_PER_ACCOUNT, MAX_RECEIPT_BYTES, MAX_USAGE_REQUIRED,
    NOT_IN_RESULT_METHOD, NOT_THE_SUBMITTER, NO_SUCH_JOB, ONE_JOB_PER_CALL, REASON_VIEW_ONLY,
    RECEIPT_TOO_LARGE, RECEIPT_VIEW_ONLY, RELEASE_CHANGED, TOO_MANY_COMPUTE_METHODS, TOO_MANY_JOBS,
    TOO_MANY_JOB_ENDINGS, TOO_MANY_JOB_INPUTS,
};
use crate::runs::{NOT_A_COMPUTE_METHOD, NO_COMPUTE_COMPONENT};
use crate::types::{Caller, HostDenied, InvocationKind};

impl HostCore {
    /// Submits a job and answers its id; the node records the caller as its submitter. A call
    /// submits at most one, under the budget its own caller stated, which `max_usage` may only
    /// lower and no xcall carries on. Logged writes only.
    pub fn job_submit(&mut self, s: Submission) -> Result<Result<String, String>, HostDenied> {
        let named = (s.inputs.iter()).fold(s.runner.len() + s.yaml.len(), |n, i| n + i.len());
        self.burn_bytes(named);
        if !self.is_logged_write() {
            return Err(self.denied("jobs.submit"));
        }
        if let Some(refused) = self.unfit_submit(&s)? {
            return Ok(Err(refused.to_owned()));
        }
        let methods = self.compute_methods();
        if methods.len() > MAX_JOB_METHODS {
            return Ok(Err(TOO_MANY_COMPUTE_METHODS.to_owned()));
        }
        let modules = match self.runner_module(&s.runner) {
            Ok(modules) => modules,
            Err(refused) => return Ok(Err(refused.to_owned())),
        };
        // A job's runs are `<job>:t<n>` and `<job>:s<tick>.<index>`, so a job id holds no `.` or `:`.
        let job = format!("j{}", self.unique_id()?.replace('.', "-"));
        self.job_changes.push(JobChange::Submit {
            job: job.clone(),
            submission: s,
            methods,
            modules,
        });
        Ok(Ok(job))
    }

    /// Cancels the caller's running job `id`: its runs are told to stop and its pending deliveries
    /// still go out. Only its submitter's account, in a logged write; the record read is charged.
    pub fn job_cancel(&mut self, id: &str) -> Result<Result<(), String>, HostDenied> {
        self.burn_call(FUEL_STATE_ACCESS, id.len());
        if !self.is_logged_write() {
            return Err(self.denied("jobs.cancel"));
        }
        let status = (self.runs.job(id)).map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        let Some(status) = status else {
            return Ok(Err(NO_SUCH_JOB.to_owned()));
        };
        if status.submitter.is_none() || status.submitter.as_deref() != self.inv.caller.account() {
            return Ok(Err(NOT_THE_SUBMITTER.to_owned()));
        }
        if status.state != JobState::Running {
            return Ok(Err(JOB_ENDED.to_owned()));
        }
        Ok(self.record_ending(JobChange::Cancel { job: id.to_owned() }))
    }

    /// Lets go of the caller's ended job `id`: the node frees the files and state a resume would
    /// need; its receipt, status and reason stay until their age cap. Only its submitter's account,
    /// in a logged write; a repeat, and a job already gone, answer ok and record nothing more.
    pub fn job_release(&mut self, id: &str) -> Result<Result<(), String>, HostDenied> {
        self.burn_call(FUEL_STATE_ACCESS, id.len());
        if !self.is_logged_write() {
            return Err(self.denied("jobs.release"));
        }
        let status = (self.runs.job(id)).map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        let Some(status) = status else {
            return Ok(Ok(()));
        };
        if status.submitter.is_none() || status.submitter.as_deref() != self.inv.caller.account() {
            return Ok(Err(NOT_THE_SUBMITTER.to_owned()));
        }
        if status.state == JobState::Running {
            return Ok(Err(JOB_RUNNING.to_owned()));
        }
        Ok(self.record_ending(JobChange::Release { job: id.to_owned() }))
    }

    /// Records a cancel or release once; refused past the call's limit of them, which bounds the
    /// scan for a repeat.
    fn record_ending(&mut self, change: JobChange) -> Result<(), String> {
        if self.job_changes.contains(&change) {
            return Ok(());
        }
        let ending = |c: &&JobChange| !matches!(c, JobChange::Submit { .. });
        if self.job_changes.iter().filter(ending).count() >= MAX_JOB_ENDINGS_PER_CALL {
            return Err(TOO_MANY_JOB_ENDINGS.to_owned());
        }
        self.job_changes.push(change);
        Ok(())
    }

    /// Resumes the failed or cancelled job `id`, which the caller submitted or whose app the caller
    /// owns, as a new job with its runner, pins and files and its done steps, under the budget the
    /// call's caller stated, which `max_usage` may only lower. A call starts at most one job.
    /// Logged writes only; the record read is charged.
    pub fn job_resume(
        &mut self,
        id: &str,
        max_usage: Option<Units>,
    ) -> Result<Result<String, String>, HostDenied> {
        self.burn_call(FUEL_STATE_ACCESS, id.len());
        if !self.is_logged_write() {
            return Err(self.denied("jobs.resume"));
        }
        let status = (self.runs.job(id)).map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        let Some(status) = status else {
            return Ok(Err(NO_SUCH_JOB.to_owned()));
        };
        let by_owner = match self.unfit_resume(max_usage, &status)? {
            Ok(by_owner) => by_owner,
            Err(refused) => return Ok(Err(refused.to_owned())),
        };
        // The job keeps its pins; each is judged again for the resuming caller, as the app's
        // owner now stands, since a pin allowed under an earlier owner's rights may not be now.
        if let Err(refused) = self.runner_module(&status.runner) {
            return Ok(Err(refused.to_owned()));
        }
        let pins = (self.runs.job_pins(id)).map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        for (package, version) in pins {
            self.burn(FUEL_STATE_ACCESS);
            let caller = self.inv.caller.account();
            if let Err(refused) = self.dir.job_module(caller, &package, &version) {
                return Ok(Err(format!("{refused}: {package}@{version}")));
            }
        }
        // Apply reads each of the job's runs and copies its kept outputs.
        self.burn(FUEL_STATE_ACCESS.saturating_mul(u64::from(status.inherits)));
        let job = format!("j{}", self.unique_id()?.replace('.', "-"));
        self.job_changes.push(JobChange::Resume {
            job: job.clone(),
            of: id.to_owned(),
            max_usage,
            by_owner,
        });
        Ok(Ok(job))
    }

    /// Whether the caller resumes the job `status` describes as the app's owner rather than its
    /// submitter, or why it cannot resume it, in a fixed order.
    fn unfit_resume(
        &self,
        max_usage: Option<Units>,
        status: &JobStatus,
    ) -> Result<Result<bool, &'static str>, HostDenied> {
        if self.inv.kind == InvocationKind::Call && self.inv.caller == Caller::System {
            return Ok(Err(NOT_IN_RESULT_METHOD));
        }
        if (self.job_changes.iter()).any(|c| !matches!(c, JobChange::Cancel { .. })) {
            return Ok(Err(ONE_JOB_PER_CALL));
        }
        let Some(account) = self.inv.caller.account() else {
            return Ok(Err(JOB_SUBMITTER_UNKNOWN));
        };
        let by_owner = status.submitter.as_deref() != Some(account);
        // The owner resumes another's job only in a call no other app made for it.
        if by_owner && (self.app_owner() != account || self.via.is_some()) {
            return Ok(Err(NOT_THE_SUBMITTER));
        }
        if self.max_usage.is_none() {
            return Ok(Err(MAX_USAGE_REQUIRED));
        }
        if max_usage.is_some_and(|u| u.fuel == 0 || u.wall_ms == 0) {
            return Ok(Err(BAD_MAX_USAGE));
        }
        if matches!(status.state, JobState::Running | JobState::Finished) || status.resumed {
            return Ok(Err(JOB_NOT_RESUMABLE));
        }
        if status.released {
            return Ok(Err(INPUTS_RELEASED));
        }
        // Its inherited runs are bound to the pins of the release it was submitted under.
        if status.release != self.release {
            return Ok(Err(RELEASE_CHANGED));
        }
        let open = (self.runs.open_jobs(&self.inv.caller))
            .map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        if open.all >= MAX_OPEN_JOBS || open.by_account >= MAX_OPEN_JOBS_PER_ACCOUNT {
            return Ok(Err(TOO_MANY_JOBS));
        }
        Ok(Ok(by_owner))
    }

    /// The pin of the package `runner` names, resolved now so the job keeps it for its life; none
    /// for a method of the app's own component. Submit and resume both judge their caller here.
    /// The lookup is charged.
    fn runner_module(&self, runner: &str) -> Result<Vec<JobModule>, &'static str> {
        let Some(ModuleRef::Package {
            package,
            version,
            method,
        }) = module_ref(runner)
        else {
            return Ok(Vec::new());
        };
        self.burn(FUEL_STATE_ACCESS);
        let module = self
            .dir
            .job_module(self.inv.caller.account(), package, version)?;
        if module.methods.len() > MAX_JOB_METHODS {
            return Err(TOO_MANY_COMPUTE_METHODS);
        }
        if !module.methods.contains_key(method) {
            return Err(NOT_A_COMPUTE_METHOD);
        }
        Ok(vec![module])
    }

    /// Job `id`'s state, the units its runs used and the files it delivered. Any run of the app;
    /// the record read is charged.
    pub fn job_status(&mut self, id: &str) -> Result<Result<JobStatus, String>, HostDenied> {
        self.burn_call(FUEL_STATE_ACCESS, id.len());
        let status = (self.runs.job(id)).map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        Ok(status.ok_or_else(|| NO_SUCH_JOB.to_owned()))
    }

    /// Job `id`'s signed receipt, only in a view: the node signs with a key no logged run may
    /// reach. The read is charged, and the receipt by its size.
    pub fn job_receipt(
        &mut self,
        id: &str,
        evidence: bool,
    ) -> Result<Result<String, String>, HostDenied> {
        self.burn_call(FUEL_STATE_ACCESS, id.len());
        if self.inv.kind != InvocationKind::View {
            return Ok(Err(RECEIPT_VIEW_ONLY.to_owned()));
        }
        let answer = (self.runs.job_receipt(id, evidence))
            .map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        // A refusal for size is owed what the node scanned before it stopped, at most the cap.
        self.burn_bytes(match &answer {
            Err(code) if code == RECEIPT_TOO_LARGE => MAX_RECEIPT_BYTES,
            Ok(receipt) => receipt.len(),
            Err(code) => code.len(),
        });
        Ok(answer)
    }

    /// Why job `id` failed or was cancelled, only in a view: a runner's reason is its own text, which
    /// no logged run may read. None while it runs or when it finished.
    pub fn job_reason(&mut self, id: &str) -> Result<Result<Option<String>, String>, HostDenied> {
        if self.inv.kind != InvocationKind::View {
            self.burn_call(FUEL_STATE_ACCESS, id.len());
            return Ok(Err(REASON_VIEW_ONLY.to_owned()));
        }
        Ok(self.job_status(id)?.map(|s| s.reason))
    }

    /// The compute methods of the running component, with their caps.
    fn compute_methods(&self) -> BTreeMap<String, ComputeCaps> {
        (self.abi.methods.iter())
            .filter_map(|(name, m)| match &m.kind {
                MethodKind::Compute(caps) => Some((name.clone(), caps.clone())),
                _ => None,
            })
            .collect()
    }

    /// Why `s` cannot be submitted, in a fixed order so every node answers the same. Each file
    /// looked up is charged, a refused submit's too.
    fn unfit_submit(&self, s: &Submission) -> Result<Option<&'static str>, HostDenied> {
        if self.inv.kind == InvocationKind::Call && self.inv.caller == Caller::System {
            return Ok(Some(NOT_IN_RESULT_METHOD));
        }
        if (self.job_changes.iter()).any(|c| !matches!(c, JobChange::Cancel { .. })) {
            return Ok(Some(ONE_JOB_PER_CALL));
        }
        if self.inv.caller.account().is_none() {
            return Ok(Some(JOB_SUBMITTER_UNKNOWN));
        }
        if self.max_usage.is_none() {
            return Ok(Some(MAX_USAGE_REQUIRED));
        }
        if s.max_usage.is_some_and(|u| u.fuel == 0 || u.wall_ms == 0) {
            return Ok(Some(BAD_MAX_USAGE));
        }
        let runner = module_ref(&s.runner);
        if let Some(ModuleRef::Own(method)) = runner {
            if !self.compute_component {
                return Ok(Some(NO_COMPUTE_COMPONENT));
            }
            let kind = self.abi.methods.get(method).map(|m| &m.kind);
            if !matches!(kind, Some(MethodKind::Compute(_))) {
                return Ok(Some(NOT_A_COMPUTE_METHOD));
            }
        } else if runner.is_none() {
            return Ok(Some(BAD_RUNNER));
        }
        if s.inputs.len() > MAX_JOB_INPUTS {
            return Ok(Some(TOO_MANY_JOB_INPUTS));
        }
        let mut seen = BTreeSet::new();
        if !s.inputs.iter().all(|id| seen.insert(id)) {
            return Ok(Some(JOB_INPUT_TWICE));
        }
        for id in std::iter::once(&s.yaml).chain(&s.inputs) {
            self.burn(FUEL_STATE_ACCESS);
            if self.provider.info(id).is_none() {
                return Ok(Some(JOB_FILE_MISSING));
            }
            if self.provider.scoped(id) {
                return Ok(Some(JOB_FILE_SCOPED));
            }
        }
        let open = (self.runs.open_jobs(&self.inv.caller))
            .map_err(|_| HostDenied::new(JOB_RECORDS_UNREADABLE))?;
        if open.all >= MAX_OPEN_JOBS
            || open.by_account >= MAX_OPEN_JOBS_PER_ACCOUNT
            || open.kept >= MAX_KEPT_JOBS_PER_SUBMITTER
        {
            return Ok(Some(TOO_MANY_JOBS));
        }
        Ok(None)
    }
}
