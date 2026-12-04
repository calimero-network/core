//! Run groups an app creates from a logged run: a fixed policy the node enforces on every run
//! started inside one ([run groups](https://calimero-network.github.io/core/protocol/compute-actions/#run-groups)).
//! The host core checks a create and records it; the node applies it and keeps the record.

/// Groups an app may have open at once, a bound on its state whoever opened them.
pub const MAX_OPEN_GROUPS: usize = 256;
/// Groups one creator may have open at once in an app.
pub const MAX_OPEN_GROUPS_PER_CREATOR: usize = 4;
/// Bytes of a group id; it has no `.` or `/`, which a group run's id and item key use.
pub const MAX_GROUP_ID_BYTES: usize = 64;

/// The soft errors of `rungroups.create`, fixed so every engine and SDK matches the same strings.
pub const MAX_USAGE_REQUIRED: &str = "MAX_USAGE_REQUIRED";
pub const BAD_MAX_USAGE: &str = "BAD_MAX_USAGE";
pub const TOO_MANY_GROUPS: &str = "TOO_MANY_GROUPS";
pub const NOT_IN_RESULT_METHOD: &str = "NOT_IN_RESULT_METHOD";
pub const ONE_GROUP_PER_CALL: &str = "ONE_GROUP_PER_CALL";
pub const GROUP_CREATOR_UNKNOWN: &str = "GROUP_CREATOR_UNKNOWN";
pub const GROUP_RECORDS_UNREADABLE: &str = "run group records are unreadable";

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
}

/// A change a logged run made to the app's groups; it reaches the outcome only if the run ends
/// `Ok`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupChange {
    Create { group: String, policy: GroupPolicy },
}

/// The app's open groups: all of them, and those the creator asking opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenGroups {
    pub all: usize,
    pub by_creator: usize,
}
