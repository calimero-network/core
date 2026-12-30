//! The engine-neutral host core of the `calimero:app` world.
//!
//! [`HostCore`] owns every state access and policy decision of one invocation; an
//! [`Engine`] only maps the WIT world onto it and enforces the [`Budget`].
//!
//! Spec: [App execution](https://calimero-network.github.io/core/protocol/execution/),
//! [The env API](https://calimero-network.github.io/core/build/host-functions/).
//! Crate guide: [`crates/app-host/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/app-host/AGENTS.md).

mod abi;
mod action;
mod blobs;
mod core;
mod engine;
mod entry;
mod files;
mod fuel;
mod jobs;
mod overlay;
mod read_set;
mod runs;
mod state;
mod time;
mod types;
mod units;
mod xcall;

pub use abi::{
    Abi, ComputeCaps, MethodAbi, MethodKind, Rate, DEFAULT_ACTION_WALL_SECS, MAX_ACTION_WALL_SECS,
    MAX_COMPUTE_FUEL, MAX_COMPUTE_MEMORY_MIB, MAX_COMPUTE_WALL_SECS, MAX_VISITOR_BODY_BYTES,
    MAX_WATCH_INTERVAL, MIN_WATCH_INTERVAL, SUPPORTED_ABI_VERSIONS,
};
pub use action::{
    subcall_key, ActionHost, ActionStart, HttpExchange, HttpHost, HttpRequest, HttpResponse,
    NoHttp, MAX_ACTION_SUBCALLS, MAX_HTTP_BODY_BYTES, MAX_HTTP_REQUESTS, MAX_RECORDED_BODY_BYTES,
    MAX_STARTED_ACTIONS,
};
pub use blobs::{blob_refs, parse_blob_id, BLOB_REF_TAG};
pub use core::action_ops::{action_id, ACTION_RESERVED_METHOD};
pub use core::compute_ops::{MAX_COMPUTE_RESULT_BYTES, MAX_PROGRESS_STEP_BYTES};
pub use core::context::MAX_LOG_BYTES;
pub use core::crypto_ops::{CRYPTO_DATA_TOO_LARGE, MAX_CRYPTO_DATA_BYTES};
pub use core::events::{
    EMIT_BAD_AUDIENCE, EMIT_DATA_TOO_LARGE, EMIT_FOREIGN_ORG, EMIT_NAME_TOO_LONG, EMIT_TOO_MANY,
    EMIT_TOO_MANY_ACCOUNTS, EMIT_TOO_MANY_VISITORS, EMIT_UNKNOWN_TEAM, EMIT_VISITORS_NOT_ACTIVE,
    MAX_AUDIENCE_ACCOUNTS, MAX_AUDIENCE_VISITORS, MAX_EVENTS, MAX_EVENT_DATA_BYTES,
    MAX_EVENT_NAME_BYTES,
};
pub use core::file_ops::{ReaderId, WriterId};
pub use core::run_limit::{
    RunLimit, RunLimitKind, ENTRY_TOO_LARGE, MAX_RUN_BYTES, MAX_WRITES, TOO_MANY_WRITES,
};
pub use core::search_ops::SEARCH_MOVED;
pub use core::storage::{
    CursorId, MAX_KEY_BYTES, MAX_OPEN_CURSORS, MAX_RANGE_BATCH, MAX_RANGE_BATCH_BYTES,
};
pub use core::xcall_ops::{
    MAX_XCALLS, MAX_XCALL_NAME_BYTES, MAX_XCALL_REFS, XCALL_BAD_TARGET, XCALL_DUPLICATE_REF,
    XCALL_TOO_MANY, XCALL_TOO_MANY_REFS,
};
pub use core::{HostCore, Progress, STATE_UNAVAILABLE};
pub use engine::{Engine, PrepareError, Prepared};
pub use entry::{entry_bytes, EntryIds, EntryOf, MAX_ENTRY_BYTES};
#[cfg(feature = "testing")]
pub use files::MemoryFiles;
pub use files::{
    is_content_type, Joined, StreamPart, BAD_CONTENT_TYPE, EGRESS_OFF, JOIN_BAD_PART,
    JOIN_DUPLICATE, JOIN_NO_PARTS, JOIN_TOO_MANY_PARTS, MAX_ARGS_HEADER_BYTES,
    MAX_CONTENT_TYPE_BYTES, MAX_JOIN_PARTS, MAX_PUBLIC_VALUE_BYTES, MAX_RUN_READ_BYTES,
    MAX_STREAM_PARTS, READ_TOO_LARGE, RUN_READ_TOO_MUCH, STREAM_BAD_RANGE, STREAM_NO_PARTS,
    STREAM_TOO_MANY_PARTS, STREAM_TWICE,
};
pub use files::{
    FileError, FileInfo, FileRead, FileWrite, Files, NewFile, NewSegment, NoFiles, ReadError,
    FILES_DISABLED, FILE_CORRUPT, FILE_FAILED, FILE_FINISHED, FILE_TOO_LARGE, FILE_TOO_MANY_NEW,
    FILE_TOO_MANY_OPEN, FILE_UNAVAILABLE, MAX_COMPUTE_FILE_BYTES, MAX_FILE_BYTES, MAX_NEW_FILES,
    MAX_OPEN_FILES, MAX_READ_CHUNK, MAX_RUN_FILE_BYTES, NO_SUCH_FILE, RUN_WROTE_TOO_MUCH,
    XCALL_BYTES_REFUSED,
};
pub use fuel::{FUEL_HOST_CALL, FUEL_PER_BYTE, FUEL_PER_RANGE_ENTRY, FUEL_STATE_ACCESS};
pub use jobs::{
    module_ref, JobChange, JobModule, JobState, JobStatus, ModuleRef, OpenJobs, Submission, Units,
    BAD_MAX_USAGE, BAD_RUNNER, INPUTS_RELEASED, JOB_ENDED, JOB_FILE_MISSING, JOB_FILE_SCOPED,
    JOB_INPUT_TWICE, JOB_NOT_RESUMABLE, JOB_RECORDS_UNREADABLE, JOB_RUNNING, JOB_SUBMITTER_UNKNOWN,
    MAX_JOB_ENDINGS_PER_CALL, MAX_JOB_ID_BYTES, MAX_JOB_INPUTS, MAX_JOB_METHODS, MAX_JOB_MODULES,
    MAX_KEPT_JOBS_PER_SUBMITTER, MAX_MODULE_REF_BYTES, MAX_OPEN_JOBS, MAX_OPEN_JOBS_PER_ACCOUNT,
    MAX_RECEIPT_BYTES, MAX_USAGE_REQUIRED, MODULE_NOT_ALLOWED, MODULE_UNAVAILABLE,
    NOT_IN_RESULT_METHOD, NOT_THE_SUBMITTER, NO_SUCH_JOB, ONE_JOB_PER_CALL, REASON_VIEW_ONLY,
    RECEIPT_TOO_LARGE, RECEIPT_VIEW_ONLY, RELEASE_CHANGED, TOO_MANY_COMPUTE_METHODS, TOO_MANY_JOBS,
    TOO_MANY_JOB_ENDINGS, TOO_MANY_JOB_INPUTS,
};
pub use read_set::{
    ReadSet, SystemRead, MAX_READ_SET_BYTES, MAX_READ_SET_KEYS, MAX_READ_SET_RANGES,
    MAX_SYSTEM_READS,
};
pub use runs::{
    ActiveRun, NoRuns, RunInput, Runs, StartedRun, MAX_ACTIVE_RUNS, MAX_COMPUTE_ARGS_BYTES,
    MAX_PIPELINE_RUN_INPUTS, MAX_RUN_INPUTS, MAX_RUN_INPUT_BYTES, MAX_STARTS_PER_RUN,
    NOT_A_COMPUTE_METHOD, NO_ACTIVE_RUN, NO_COMPUTE_COMPONENT, RUN_ARGS_TOO_LARGE,
    RUN_DUPLICATE_INPUT, RUN_INPUTS_TOO_LARGE, RUN_INPUT_MISSING, RUN_RECORDS_UNREADABLE,
    RUN_TOO_MANY_ACTIVE, RUN_TOO_MANY_INPUTS, RUN_TOO_MANY_STARTS,
};
pub use state::{stored_key, Entries, KeyValue, ReadFault, StateView, GENERATION};
pub use types::{
    Audience, Budget, Caller, ComputeCtx, Directory, Event, HostDenied, InvalidInvocation,
    Invocation, InvocationKind, OrgRole, Outcome, Status, TimerCtx, TrapKind, Usage, Write, Xcall,
    CALL_WALL_CLOCK, DEFAULT_FUEL, DEFAULT_MEMORY_PAGES, WALL_CLOCK_EXCEEDED,
};
pub use units::{UnitMeter, UnitTap, USAGE_BAD_UNIT, USAGE_NOT_METERED, USAGE_TOO_MANY_UNITS};
pub use xcall::{
    sync_xcall_key, SyncXcall, XcallHost, XcallKind, XcallRequest, MAX_SYNC_XCALLS,
    MAX_SYNC_XCALL_ARGS_BYTES, MAX_SYNC_XCALL_RESULT_BYTES, XCALL_SYNC_SELF, XCALL_SYNC_TOO_MANY,
    XCALL_SYNC_UNAVAILABLE,
};
