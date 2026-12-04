//! Run groups an app creates from a logged run: a fixed policy the node enforces on every run
//! started inside one ([run groups](https://calimero-network.github.io/core/protocol/compute-actions/#run-groups)).
//! The host core checks a create and records it; the node applies it and keeps the record.

use std::collections::BTreeMap;

use crate::types::Caller;

/// Groups an app may have open at once, a bound on its state whoever opened them.
pub const MAX_OPEN_GROUPS: usize = 256;
/// Groups one creator may have open at once in an app.
pub const MAX_OPEN_GROUPS_PER_CREATOR: usize = 4;
/// Bytes of a group id; it has no `.` or `/`, which a group run's id and item key use.
pub const MAX_GROUP_ID_BYTES: usize = 64;
/// Bytes of a label; a label has no `.` or `/`, which a group run's id and item key use.
pub const MAX_LABEL_BYTES: usize = 128;
/// Distinct labels one group's runs are started under.
pub const MAX_GROUP_LABELS: usize = 256;
/// Runs one group starts, dropped ones included.
pub const MAX_GROUP_RUNS: u64 = 20_000;
/// Files a group declares as its inputs.
pub const MAX_GROUP_INPUTS: usize = 1024;
/// Files one group run's inputs expand to.
pub const MAX_GROUP_RUN_INPUTS: usize = 10_000;
/// Item rows one start's inputs read to expand, empty items included.
pub const MAX_EXPANDED_ITEMS: usize = 10_000;
/// Splices in one group start.
pub const MAX_SPLICES: usize = 16;
/// Bytes of one group run's result as kept to splice (normalized JSON): what bounds a start's
/// spliced arguments by its counts alone.
pub const MAX_GROUP_RESULT_BYTES: usize = 4096;
/// Final labels a group names.
pub const MAX_FINAL_LABELS: usize = 64;

/// The soft errors of `rungroups.create`, fixed so every engine and SDK matches the same strings.
pub const MAX_USAGE_REQUIRED: &str = "MAX_USAGE_REQUIRED";
pub const BAD_MAX_USAGE: &str = "BAD_MAX_USAGE";
pub const TOO_MANY_GROUPS: &str = "TOO_MANY_GROUPS";
pub const NOT_IN_RESULT_METHOD: &str = "NOT_IN_RESULT_METHOD";
pub const ONE_GROUP_PER_CALL: &str = "ONE_GROUP_PER_CALL";
pub const GROUP_CREATOR_UNKNOWN: &str = "GROUP_CREATOR_UNKNOWN";
pub const GROUP_RECORDS_UNREADABLE: &str = "run group records are unreadable";
pub const BAD_FILE_BYTES: &str = "BAD_FILE_BYTES";
pub const INPUT_TOO_LARGE: &str = "INPUT_TOO_LARGE";

/// The soft errors of `runs.start-in`.
pub const NO_SUCH_GROUP: &str = "NO_SUCH_GROUP";
pub const BAD_LABEL: &str = "BAD_LABEL";
pub const BUDGET_EXHAUSTED: &str = "BUDGET_EXHAUSTED";
pub const INDEX_TAKEN: &str = "INDEX_TAKEN";
pub const TOO_MANY_LABELS: &str = "TOO_MANY_LABELS";
pub const TOO_MANY_GROUP_RUNS: &str = "TOO_MANY_GROUP_RUNS";
pub const TOO_MANY_GROUP_INPUTS: &str = "TOO_MANY_GROUP_INPUTS";
pub const INPUT_NOT_NAMEABLE: &str = "INPUT_NOT_NAMEABLE";
pub const INPUT_NOT_IN_GROUP: &str = "INPUT_NOT_IN_GROUP";
pub const SELECTOR_NOT_READY: &str = "SELECTOR_NOT_READY";
pub const EXPANSION_TOO_LARGE: &str = "EXPANSION_TOO_LARGE";
pub const BAD_SPLICE: &str = "BAD_SPLICE";
pub const TOO_MANY_FINAL_LABELS: &str = "TOO_MANY_FINAL_LABELS";
pub const NO_RESULT: &str = "NO_RESULT";
pub const BAD_RESULT: &str = "BAD_RESULT";
pub const RESULTS_TOO_LARGE: &str = "RESULTS_TOO_LARGE";
/// `runs.start-in`'s codes for the room `runs.start` answers in words.
pub const GROUP_RUN_NO_ROOM: &str = "RUN_TOO_MANY_ACTIVE";
pub const GROUP_RUN_TOO_MANY_STARTS: &str = "RUN_TOO_MANY_STARTS";

/// Fuel and the jobs' own wall time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Units {
    pub fuel: u64,
    pub wall_ms: u64,
}

/// What a group's creator fixes for its whole life.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupPolicy {
    pub max_usage: Option<Units>,
    /// Files the group's runs may name by position.
    pub inputs: Vec<String>,
    /// The most bytes one file of the group holds: each declared input and each output of its
    /// runs, so what a run reads is bounded by its count of files, never by their sizes.
    pub max_file_bytes: u64,
    /// Labels whose outputs leave the app; every other output is held.
    pub final_labels: Vec<String>,
}

/// What a splice puts into a run's args.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpliceSource {
    /// Results of `label`'s done runs, `count` from position `from`, over its ended prefix.
    Results {
        label: String,
        from: u32,
        count: u32,
    },
    /// Ids of this run's own inputs, `count` from position `from`, in expansion order.
    Inputs { from: u32, count: u32 },
}

/// The JSON value at `pointer` (RFC 6901) of a run's args, replaced by what `source` names: one
/// value, or a list of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSplice {
    pub pointer: String,
    pub source: SpliceSource,
    pub list: bool,
}

/// A file a group run reads, named by position, never by id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupInput {
    /// The group's declared input at this position.
    Declared(u32),
    /// `count` outputs of `label` from position `from`, over its done runs in index order.
    Outputs {
        label: String,
        from: u32,
        count: u32,
    },
}

/// A change a logged run made to the app's groups; it reaches the outcome only if the run ends
/// `Ok`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupChange {
    Create {
        group: String,
        policy: GroupPolicy,
    },
    /// Later outputs of `label` are held.
    CloseLabel {
        group: String,
        label: String,
    },
}

/// The app's open groups: all of them, and those the creator asking opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenGroups {
    pub all: usize,
    pub by_creator: usize,
}

/// A group as a run sees it: who may act on it and what its budget has left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupInfo {
    pub principal: Caller,
    pub via: Option<String>,
    pub open: bool,
    /// What its budget has left to grant.
    pub left: Units,
    /// Each label's next index: how many runs were started under it.
    pub next: BTreeMap<String, u32>,
    /// The policy's most bytes for one file.
    pub file_bytes: u64,
}

/// Caps a group run asks for below its method's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub fuel: u64,
    pub memory_mib: u32,
    pub wall_secs: u32,
}

/// The group, label and index a run was started under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupLink {
    pub group: String,
    pub label: String,
    pub index: u32,
}

impl GroupLink {
    /// The run's id, fixed by the link so the same start never makes a second run.
    #[must_use]
    pub fn run_id(&self) -> String {
        group_run_id(&self.group, &self.label, self.index)
    }
}

/// The id of the run started in `group` under `label` and `index`.
#[must_use]
pub fn group_run_id(group: &str, label: &str, index: u32) -> String {
    format!("{group}.{label}.{index}")
}

/// Whether `label` may name runs of a group.
#[must_use]
pub fn label_fits(label: &str) -> bool {
    !label.is_empty() && label.len() <= MAX_LABEL_BYTES && !label.contains(['.', '/'])
}
