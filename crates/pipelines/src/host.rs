//! What the library uses from the node. It is blind: the node hands it status, counts and usage
//! per run, never a file id, hash, size or result, and it names outputs by label and position.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Fuel and wall time, the only units a budget or a run's usage is counted in.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Units {
    pub fuel: u64,
    pub wall_ms: u64,
}

/// A method's caps, or a step's limits lowering them.
pub use calimero_pipeline::Caps;

/// The rules a group is created with; the node fixes the principal and readers itself.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Policy {
    pub max_usage: Option<Units>,
    pub final_labels: Vec<String>,
    pub modules: Vec<String>,
    /// SHA-256 of the canonical definition, hex; the node stores it as driver-asserted.
    pub definition: String,
    /// The refs the caller passed; runs name them by position (`Input::Declared`).
    pub inputs: Vec<String>,
    pub result_method: String,
    /// A retry's group: pin the compute and modules that group pinned, not the current release's.
    pub pin_from: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupState {
    Open,
    Cancelling,
    Ended,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GroupInfo {
    pub state: GroupState,
    pub started: u32,
    pub active: u32,
    /// Ended runs; also the highest `seq` the group gave.
    pub ended: u64,
}

/// A file a run reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Input {
    /// The group's declared input at this position.
    Declared(u32),
    /// `count` outputs of `label` from position `from`, counted over its done runs in index order.
    Outputs {
        label: String,
        from: u32,
        count: u32,
    },
}

/// What the node puts into a run's args without the driver reading it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Source {
    /// Results of `label`'s done runs, counted by position in index order.
    Results {
        label: String,
        from: u32,
        count: u32,
    },
    /// Ids of this run's own inputs, counted by position in the spec's expansion order.
    Inputs { from: u32, count: u32 },
}

/// Replace the JSON value at `pointer` (RFC 6901) in a run's args with what `source` names: one
/// value, or a list of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Splice {
    pub pointer: String,
    pub source: Source,
    pub list: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartSpec {
    pub label: String,
    /// The label's next index; the node refuses any other, so an item never starts twice.
    pub index: u32,
    pub method: String,
    pub module: Option<String>,
    pub args: Vec<u8>,
    pub splices: Vec<Splice>,
    pub inputs: Vec<Input>,
    pub limits: Option<Caps>,
    pub pool: Option<String>,
    pub cache: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemState {
    Done,
    Failed,
    Cancelled,
    Cached,
    /// The start failed when its entry applied.
    Dropped,
}

impl ItemState {
    #[must_use]
    pub fn ok(self) -> bool {
        matches!(self, Self::Done | Self::Cached)
    }
}

/// One ended run, as a result callback receives it and `list` answers it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
    pub label: String,
    pub index: u32,
    pub state: ItemState,
    /// A stable code, never a job's message.
    pub reason: Option<String>,
    pub outputs: u32,
    pub usage: Units,
    pub seq: u64,
}

/// A start the node accepted; a memo hit ended at once and answers its item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Started {
    pub cached: Option<Item>,
}

/// Why the node refused a group call, parsed from its fixed codes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// The app has no free active-run slot (`RUN_TOO_MANY_ACTIVE`).
    NoRoom,
    /// This call made the most group starts one call may (`RUN_TOO_MANY_STARTS`).
    TooManyStarts,
    /// The budget left grants nothing (`BUDGET_EXHAUSTED`).
    OverBudget,
    /// The index is not the label's next (`INDEX_TAKEN`).
    IndexTaken,
    /// A run is still active (`RUNS_ACTIVE`).
    RunsActive,
    /// A write or event past the call's limits (`RUN_LIMIT`).
    RunLimit,
    /// Any other code; it fails what asked for it.
    Other(String),
}

impl Refusal {
    #[must_use]
    pub fn parse(code: &str) -> Self {
        match code {
            "RUN_TOO_MANY_ACTIVE" => Self::NoRoom,
            "RUN_TOO_MANY_STARTS" => Self::TooManyStarts,
            "BUDGET_EXHAUSTED" => Self::OverBudget,
            "INDEX_TAKEN" => Self::IndexTaken,
            "RUNS_ACTIVE" => Self::RunsActive,
            "RUN_LIMIT" => Self::RunLimit,
            other => Self::Other(other.to_owned()),
        }
    }

    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::NoRoom => "RUN_TOO_MANY_ACTIVE",
            Self::TooManyStarts => "RUN_TOO_MANY_STARTS",
            Self::OverBudget => "BUDGET_EXHAUSTED",
            Self::IndexTaken => "INDEX_TAKEN",
            Self::RunsActive => "RUNS_ACTIVE",
            Self::RunLimit => "RUN_LIMIT",
            Self::Other(code) => code,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Budget {
    pub max: Units,
    /// Rounded down by the node; a hint for sizing a wave.
    pub left: Units,
}

/// What the queue would take now; a hint, never read by apply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Room {
    pub runs: u32,
}

/// The node and the app's state, as one decision sees them. A decision's writes and starts commit
/// together or not at all.
pub trait Host {
    fn read(&self, key: &[u8]) -> Option<Vec<u8>>;
    /// Refused (`RunLimit`) past the call's write limits, writing nothing.
    fn write(&mut self, key: &[u8], value: &[u8]) -> Result<(), Refusal>;
    fn remove(&mut self, key: &[u8]) -> Result<(), Refusal>;

    /// The entry's applied timestamp.
    fn now_ms(&self) -> u64;
    /// A file the release's signed manifest declares as data.
    fn release_file(&self, path: &str) -> Option<Vec<u8>>;
    /// The methods of the release's own compute (`None`) or of a pinned module, with their caps.
    fn methods(&self, module: Option<&str>) -> Option<BTreeMap<String, Caps>>;
    /// Each pool's memory ceiling in MiB.
    fn pools(&self) -> BTreeMap<String, u32>;

    fn create_group(&mut self, policy: &Policy) -> Result<String, Refusal>;
    fn group(&self, group: &str) -> Option<GroupInfo>;
    /// Refused while a run is active.
    fn end_group(&mut self, group: &str, ok: bool, reason: &str) -> Result<(), Refusal>;
    /// Flags every active run cancelled; each ends through its own final.
    fn cancel_group(&mut self, group: &str) -> Result<(), Refusal>;
    fn cancel_label(&mut self, group: &str, label: &str) -> Result<(), Refusal>;

    fn start(&mut self, group: &str, spec: &StartSpec) -> Result<Started, Refusal>;
    /// Ended runs with `seq > after`, in `seq` order, at most `max`.
    fn list(&self, group: &str, after: u64, max: u32) -> Vec<Item>;
    /// `None` for a group without a budget.
    fn budget(&self, group: &str) -> Option<Budget>;
    fn room(&self, pool: Option<&str>) -> Room;

    /// An app event, sent in this decision's outcome to whoever receives the app's events.
    fn emit(&mut self, kind: &str, data: &serde_json::Value) -> Result<(), Refusal>;
}

#[cfg(test)]
mod tests {
    use super::Refusal;

    #[test]
    fn a_refusal_reads_back_from_its_code() {
        for r in [
            Refusal::NoRoom,
            Refusal::TooManyStarts,
            Refusal::OverBudget,
            Refusal::IndexTaken,
            Refusal::RunsActive,
            Refusal::RunLimit,
            Refusal::Other("UNKNOWN_MODULE".into()),
        ] {
            assert_eq!(Refusal::parse(r.code()), r);
        }
    }
}
