//! A library on a mock node, with decisions that commit whole or not at all.

use std::collections::BTreeMap;

use crate::host::{Caps, Host, Item, ItemState, Policy, Units};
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
        }
    }

    /// One decision: whatever it wrote or started is dropped if it fails, as a trapped call's
    /// outcome is.
    pub fn decide(
        &mut self,
        f: impl FnOnce(&Pipelines, &mut MockHost) -> Result<(), PipelineError>,
    ) -> Result<(), PipelineError> {
        let before = self.host.clone();
        self.host.new_call();
        let result = f(&self.lib, &mut self.host);
        if result.is_err() {
            self.host = before;
        }
        result
    }

    /// Delivers the oldest queued callback; false when none is queued.
    pub fn deliver(&mut self) -> bool {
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

    pub fn head(&self, group: &str) -> Head {
        self.lib.head(&self.host, group).unwrap().unwrap()
    }

    pub fn step(&self, group: &str, step: &str) -> StepRow {
        self.lib.step(&self.host, group, step).unwrap().unwrap()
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
        self.lib.put_head(&mut self.host, &head);
        for (name, fan) in steps {
            let row = StepRow {
                status: StepStatus::Running,
                fan: *fan,
                started: fan.total,
                ..StepRow::default()
            };
            self.lib.put_step(&mut self.host, &group, name, &row);
            for index in 0..fan.total.min(crate::mock::MAX_ACTIVE_RUNS) {
                self.start(&group, name, index);
            }
        }
        let mut meta = self.lib.meta(&self.host).unwrap();
        meta.active.push(group.clone());
        self.lib.put_meta(&mut self.host, &mut meta);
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
