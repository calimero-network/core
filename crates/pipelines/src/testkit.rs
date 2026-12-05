//! A library on a mock node, with decisions that commit whole or not at all.

use std::collections::BTreeMap;

use crate::host::{Caps, Host, Item, ItemState, Policy, Units};
use crate::machine::NewRun;
use crate::mock::MockHost;
use crate::rows::{FanOut, Head, StepRow, StepStatus};
use crate::{PipelineError, Pipelines};

pub(crate) const CAPS: Caps = Caps {
    fuel: 1_000,
    memory_mib: 64,
    wall_secs: 10,
};
pub(crate) const USED: Units = Units {
    fuel: 10,
    wall_ms: 1_000,
};

pub(crate) struct Sim {
    pub host: MockHost,
    pub lib: Pipelines,
    /// The budget the next `open` gives its run.
    pub budget: Option<Units>,
    /// Whether a decision keeps a copy to drop a failed one with; a large fan-out turns it off,
    /// and a decision that fails then fails the test.
    pub snapshots: bool,
    /// The most rows one decision read and wrote, and runs it started.
    pub peak: Peak,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Peak {
    pub reads: u64,
    pub writes: u64,
    pub starts: u64,
}

impl Sim {
    pub fn new() -> Self {
        let mut host = MockHost::default();
        let _prev = host
            .methods
            .insert(None, BTreeMap::from([("m".to_owned(), CAPS)]));
        Self {
            host,
            lib: Pipelines::new("p"),
            budget: None,
            snapshots: true,
            peak: Peak::default(),
        }
    }

    /// One decision: whatever it wrote or started is dropped if it fails, as a trapped call's
    /// outcome is.
    pub fn decide(
        &mut self,
        f: impl FnOnce(&Pipelines, &mut MockHost) -> Result<(), PipelineError>,
    ) -> Result<(), PipelineError> {
        self.host.new_call();
        let c = &self.host.counts;
        let at = (c.reads.get(), c.writes, c.starts);
        let before = self.snapshots.then(|| self.host.clone());
        let result = f(&self.lib, &mut self.host);
        let c = &self.host.counts;
        let p = &mut self.peak;
        p.reads = p.reads.max(c.reads.get() - at.0);
        p.writes = p.writes.max(c.writes - at.1);
        p.starts = p.starts.max(c.starts - at.2);
        match before {
            Some(before) if result.is_err() => self.host = before,
            None => assert!(
                result.is_ok(),
                "a decision failed with no snapshot to drop it: {result:?}"
            ),
            Some(_) => {}
        }
        result
    }

    /// Delivers the oldest queued callback, after the node ends the runs a cancel flagged; false
    /// when none is queued.
    pub fn deliver(&mut self) -> bool {
        self.host.end_cancelled();
        let Some((group, item)) = self.host.outbox.pop_front() else {
            return false;
        };
        let _r = self.decide(|lib, host| lib.on_result(host, &group, &item));
        true
    }

    pub fn deliver_all(&mut self) {
        while self.deliver() {}
    }

    /// Loses the oldest queued callback, as a final over the log's cap loses its outcome.
    pub fn lose(&mut self) {
        let _lost = self.host.outbox.pop_front();
    }

    pub fn tick(&mut self) -> Result<(), PipelineError> {
        self.decide(|lib, host| lib.drive(host))
    }

    pub fn finish(&mut self, group: &str, label: &str, index: u32, state: ItemState) -> Item {
        self.host.finish(group, label, index, state, 1, USED)
    }

    /// Whether every run of `group` still going is flagged cancelled.
    pub fn all_flagged(&self, group: &str) -> bool {
        self.host.groups[group]
            .runs
            .values()
            .all(|r| r.ended || r.cancelled)
    }

    pub fn head(&self, group: &str) -> Head {
        self.lib.head(&self.host, group).unwrap().unwrap()
    }

    pub fn step(&self, group: &str, step: &str) -> StepRow {
        self.lib.step(&self.host, group, step).unwrap().unwrap()
    }

    /// Opens a run of `yaml` with `n` files per input and these params, in one decision.
    pub fn open(
        &mut self,
        yaml: &str,
        inputs: &[(&str, u32)],
        params: &[(&str, serde_json::Value)],
    ) -> Result<String, PipelineError> {
        let pipeline = calimero_pipeline::compile(yaml).unwrap();
        let json = String::from_utf8(calimero_pipeline::canonical_json(&pipeline)).unwrap();
        let secret = pipeline.params.iter().filter(|(_, p)| p.secret);
        let secret_params = secret.map(|(name, _)| name.clone()).collect();
        let new = NewRun {
            pipeline,
            hash: hash_of(&json),
            json,
            inputs: inputs
                .iter()
                .map(|(name, n)| {
                    (
                        (*name).to_owned(),
                        (0..*n).map(|i| format!("{name}{i}")).collect(),
                    )
                })
                .collect(),
            params: params
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
            caller: "alice".into(),
            max_usage: self.budget,
            limits: BTreeMap::new(),
            retry_of: None,
            key: None,
            secret_params,
        };
        let mut id = String::new();
        self.decide(|lib, host| {
            id = lib.open(host, new)?;
            Ok(())
        })?;
        Ok(id)
    }

    /// Puts `yaml`'s canonical JSON in the release, as `pipelines/<name>.json`.
    pub fn publish(&mut self, yaml: &str) {
        let p = calimero_pipeline::compile(yaml).unwrap();
        let path = format!("pipelines/{}.json", p.name);
        let _prev = self
            .host
            .files
            .insert(path, calimero_pipeline::canonical_json(&p));
    }

    /// `start` as one call of `caller`.
    pub fn launch(
        &mut self,
        caller: &str,
        req: &crate::StartRequest,
    ) -> Result<crate::RunStarted, PipelineError> {
        let mut out = None;
        self.decide(|lib, host| {
            out = Some(lib.start(host, caller, req)?);
            Ok(())
        })?;
        Ok(out.expect("a start that succeeded answers its run"))
    }

    /// What run `index` of `label` was started with.
    pub fn spec(&self, group: &str, label: &str, index: u32) -> crate::host::StartSpec {
        self.host.spec(group, label, index).cloned().unwrap()
    }

    /// Ends every active run done, one output each, and delivers the callbacks.
    pub fn finish_all(&mut self, group: &str) {
        for (label, index) in self.host.active(group) {
            let _i = self.finish(group, &label, index, ItemState::Done);
        }
        self.deliver_all();
    }

    /// Starts run `index` of `label` at the node, outside any decision.
    pub fn start(&mut self, group: &str, label: &str, index: u32) {
        self.host.new_call();
        let spec = crate::host::StartSpec {
            label: label.to_owned(),
            index,
            method: "m".into(),
            ..Default::default()
        };
        let _s = self.host.start(group, &spec).unwrap();
    }

    /// A run whose steps are all running with every run counted as started, written by hand;
    /// the node starts as many as fit, a test starts the rest.
    pub fn open_running(&mut self, steps: &[(&str, FanOut)]) -> String {
        let group = self.host.create_group(&Policy::default()).unwrap();
        let head = Head {
            id: group.clone(),
            steps: steps.iter().map(|(n, _)| (*n).to_owned()).collect(),
            ..Head::default()
        };
        self.lib.put_head(&mut self.host, &head).unwrap();
        for (name, fan) in steps {
            let row = StepRow {
                status: StepStatus::Running,
                fan: *fan,
                started: fan.total,
                ..StepRow::default()
            };
            self.lib
                .put_step(&mut self.host, &group, name, &row)
                .unwrap();
            for index in 0..fan.total.min(crate::mock::MAX_ACTIVE_RUNS) {
                self.start(&group, name, index);
            }
        }
        let mut meta = self.lib.meta(&self.host).unwrap();
        meta.active.push(group.clone());
        self.lib.put_meta(&mut self.host, &mut meta).unwrap();
        group
    }
}

pub(crate) fn fan(total: u32, allowed: u32) -> FanOut {
    FanOut {
        total,
        items: total,
        batch: 1,
        allowed,
    }
}

/// A stand-in for the definition's SHA-256: distinct definitions get distinct rows.
pub(crate) fn hash_of(json: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    json.hash(&mut h);
    format!("{:016x}", h.finish())
}
