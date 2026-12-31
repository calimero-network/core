//! The component executor's side of an app group: what a `calimero:app` component's
//! entries are, and how a replica applies them.
//!
//! An app runs on one executor, chosen once from its bundle's WASM when the app is
//! created ([`crate::types::Executor`]) and recorded by its `init` entry in the
//! group's state. A component (the v2 SDK) runs on wasmtime through the host core
//! (`calimero-app-host`); the leader appends `{ call, outcome { status, result,
//! error, diff, events, logs } }` and every replica applies the diff, never
//! re-executing. The entries here ([`ComponentCmd`]) are a format of their own,
//! applied to a keyspace of their own (`app::rows::CKV`), so a replica never
//! applies a component's diff to an SDK 0.12 app's state (which no longer runs,
//! [`crate::app::WASMER_GONE`]) or the other way round.
//!
//! Storage: the component's keys are hidden rows of the group's state (sealed, keyed by an
//! HMAC), and a replica keeps them in memory too, ordered, as a persistent map ([`Kv`]): a run
//! gets the current version as its `StateView` (ordered `range` scans), and `apply` writes the
//! next one sharing everything it does not change, so a run holding the previous one costs a
//! write O(log n) copied nodes, never a copy of the whole state. The map is rebuilt from the
//! rows on a restart and after a snapshot install. Host records (`last_id`, `timers`,
//! `install_ts_ms`, `last_ts_ms`, idempotency, blob records, the usage book) are never keys the
//! app sees ([Storage](https://calimero-network.github.io/core/protocol/execution/#storage)).
//!
//! Usage: every logged `init`, call and tick carries what its run cost
//! ([`RunUsage`]), measured by the leader, and so does each action attempt's end
//! (`componentActionEnd`) and the entry that records a call or tick that timed out
//! (`componentUnloggedRun`). A replica adds the entry's figures to the
//! app's usage book ([`ComponentHead::usage`], a [`UsageBook`], per UTC day of the entry's timestamp)
//! as it applies the entry and never measures anything itself, so every replica holds
//! the same totals, wall-clock time included.

pub mod action;
pub mod blobs;
pub mod budget;
mod holds;
pub mod job_deliveries;
pub mod job_receipts;
pub(crate) mod job_ticks;
pub mod jobs;
mod proofs;
pub mod records;
mod runs;
pub mod tables;
pub mod xcall;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Weak};

use calimero_app_host as host;
use calimero_log::{Bytes, GroupState, StateTx};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::error;

use crate::app::{rows, AppMachine, Status, Write};
use crate::component::action::{ActionOut, ActionRecord, ActionsHead};
use crate::component::blobs::{diff_deltas, ref_deltas, BlobTable, MAX_COLLECT_QUEUE};
use crate::component::xcall::{XcallFrom, XcallHead, XcallOut};
use crate::idempotency;
use crate::node::Node;
use crate::types::{AppId, Audience, Caller, EventRecord, RestorePointFile};

pub use calimero_control_plane::secrets::{
    run_secret_values, InstanceSecret, InstanceSecrets, SecretValue, MAX_SECRET_VALUE_BYTES,
    SECRET_VALUE_SIZE,
};
pub use runs::{
    Attempt, AttemptEntry, ComputeStart, FailedReason, Final, FinalEntry, FinalOutcome,
    ReceiptSigner, RunCaps, RunInputRef, RunOrigins, RunRecord, RunState, DEADLINE_GRACE,
    FINISHED_RUNS_KEPT, MAX_ATTEMPTS,
};

/// An event a run emitted, with its audience, judged when the event goes out
/// ([Events](https://calimero-network.github.io/core/protocol/reads/#events)).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventOut {
    pub kind: String,
    pub data: Value,
    pub audience: Audience,
    /// The key of the public link visitor whose run emitted a `caller` event: the leader sets
    /// it only once the cluster version brings `visitorEvents`, so an older replica never
    /// meets it
    /// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visitor: Option<String>,
}

/// What running an invocation produced, as the log stores it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub status: Status,
    #[serde(default)]
    pub result: Value,
    /// `AppError`: `{ code, fields }`; `Trap`: `{ kind, detail }`; else `null`.
    #[serde(default)]
    pub error: Value,
    #[serde(default)]
    pub diff: Vec<Write>,
    #[serde(default)]
    pub events: Vec<EventOut>,
    // No app log: the run's log lines (`env::log`, stdout, stderr) may hold user data, so the
    // entry keeps none, and apply never read them. An entry an earlier release logged carries a
    // `logs` key, which is ignored on read (`a_runs_log_lines_never_reach_its_entry`).
    /// The xcalls the run sent; empty unless `Ok`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub xcalls: Vec<XcallOut>,
    /// The actions the run started; empty unless `Ok`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionOut>,
    /// The run's outbound requests and what came back, kept whatever the status:
    /// the entry is their record, so followers and replays never fetch again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http: Vec<HttpRecord>,
    /// The files the run finished: their marks only, the ciphertext never enters the log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileMark>,
    /// The files among `files` made by `files.join`: each lists its parts' segments, and applying
    /// it forgets the parts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joins: Vec<JoinMark>,
    /// What the run cost, as the leader measured it; an entry that carries none cost
    /// nothing.
    #[serde(default)]
    pub usage: RunUsage,
    /// The parts a view answered as a stream (a file's id and byte range); never logged.
    #[serde(skip)]
    pub stream: Vec<(String, Option<(u64, u64)>)>,
    /// The compute runs the run started; empty unless `Ok`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compute_starts: Vec<ComputeStart>,
    /// The active runs the run asked to cancel; empty unless `Ok`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compute_cancels: Vec<String>,
    /// The jobs the run submitted; empty unless `Ok`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub job_changes: Vec<jobs::JobChange>,
    /// Whether an xcall past a full outbox goes to the dead letters alone, the messages
    /// queued before it staying queued; the leader sets it for a run that sent any. An entry
    /// without it skips every queued message
    /// ([Outbox](https://calimero-network.github.io/core/protocol/xcall/#outbox)).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_queue: bool,
    /// The most linear memory the engine granted the run, in bytes, for this node's memory
    /// meter ([`crate::usage`]); `None` for a run the engine never ran (a fault before it
    /// started). Never in the entry: only the node that ran it bills it.
    #[serde(skip)]
    pub peak_memory: Option<u64>,
}

/// A file `files.join` made and the files it consumed, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinMark {
    /// Hex id of the joined file.
    pub id: String,
    /// Hex ids of its parts.
    pub parts: Vec<String>,
}

/// One outbound request of a logged run and its response, as the entry records it:
/// the request as the app made it (secret placeholders, never secrets), the response as
/// the outbound gate handed it back (secrets redacted); bodies cut to
/// `calimero_app_host::MAX_RECORDED_BODY_BYTES`, with their full lengths
/// ([Outbound HTTP from component calls](https://calimero-network.github.io/core/protocol/execution/#outbound-http-from-component-calls)).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpRecord {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: calimero_log::Bytes,
    pub body_len: usize,
    /// The response's status; `None` when there was none (`error` says why).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default)]
    pub response_headers: Vec<(String, String)>,
    #[serde(default)]
    pub response_body: calimero_log::Bytes,
    #[serde(default)]
    pub response_body_len: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<host::HttpExchange> for HttpRecord {
    fn from(x: host::HttpExchange) -> Self {
        let (status, response_headers, response_body, error) = match x.response {
            Ok(r) => (Some(r.status), r.headers, r.body, None),
            Err(e) => (None, Vec::new(), Vec::new(), Some(e)),
        };
        Self {
            method: x.request.method,
            url: x.request.url,
            headers: x.request.headers,
            body: calimero_log::Bytes(x.request.body),
            body_len: x.request_body_len,
            status,
            response_headers,
            response_body: calimero_log::Bytes(response_body),
            response_body_len: x.response_body_len,
            error,
        }
    }
}

/// What a run finished of a file, as the log carries it (its bytes live outside the log, by
/// `id`); applying it records the file as a blob of the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMark {
    /// Hex file id: the hash of the segment list, the blob's name.
    pub id: String,
    /// Plaintext bytes.
    pub size: u64,
    /// SHA-256 of the content.
    pub sha256: Bytes,
    /// Hex SHA-256 of each segment, in order; at least one.
    pub segments: Vec<String>,
    /// The content type it was made or uploaded with; absent for none. A file the app holds
    /// already keeps its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// The byte body of a call: its file's mark and who sent it. The entry that carries it records
/// the file and charges its bytes; a call that did not end `Ok` carries none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallBody {
    pub mark: FileMark,
    /// Who the file is recorded as sent by: an account (a person's body, or an API key's), the
    /// public link a visitor sent it through ([`link_uploader`]), or the app or job a ref came
    /// from (`app:`, `job:`).
    pub uploader: String,
    /// For a body a public link's visitor sent: the visitor's key, the link being the
    /// `uploader`. Absent for every other body, so an account's entry is written as before and
    /// one logged before reads unchanged; carried only once the cluster version brings
    /// `visitorBodies`
    /// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visitor: Option<String>,
    /// For a delivered ref: the apps its bytes came from, the sending app among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// For a body or ref the app held already when the entry was built: it only updates the
    /// record's sources and is charged nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub known: bool,
}

/// The uploader a public link's visitors' bodies are recorded and budgeted under: the link,
/// never the visitor's key, which a visitor mints for free.
#[must_use]
pub fn link_uploader(link: &str) -> String {
    format!("link:{link}")
}

impl FileMark {
    /// The segment hashes, when the list is not empty, is well formed and hashes to `id`.
    #[must_use]
    pub fn segment_hashes(&self) -> Option<Vec<[u8; 32]>> {
        let hashes: Vec<[u8; 32]> = self
            .segments
            .iter()
            .map(|s| parse_hex32(s))
            .collect::<Option<_>>()?;
        (!hashes.is_empty() && hex::encode(crate::files::file_id(&hashes)) == self.id)
            .then_some(hashes)
    }
}

#[cfg(test)]
impl FileMark {
    /// The id of the file of one segment `[n; 32]`.
    pub(crate) fn fixture_id(n: u8) -> [u8; 32] {
        crate::files::file_id(&[[n; 32]])
    }

    /// A well-formed mark of one segment `[n; 32]`, with its real id.
    pub(crate) fn fixture(n: u8, size: u64) -> Self {
        Self {
            content_type: None,
            id: hex::encode(Self::fixture_id(n)),
            size,
            sha256: Bytes(vec![n + 1; 32]),
            segments: vec![hex::encode([n; 32])],
        }
    }
}

/// What one logged run cost, measured by the leader and stored in its entry;
/// a follower adds these figures up and never measures them again. `fuel`,
/// `wall_ms` and `writes` are the run's whatever its status (`writes` is the host
/// core's count of `put`s and `delete`s); `bytes_written` (keys and values of the
/// diff) and `events` are what the entry commits, so nothing unless it is `Ok`.
/// A call or tick that timed out is not logged as a call; its leader logs what it used after it (`ComponentCmd::UnloggedRun`), as an action attempt's end
/// carries its own (`ComponentCmd::ActionEnd::usage`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunUsage {
    pub fuel: u64,
    /// The run's thread CPU time on the leader, in milliseconds (wall time off Unix;
    /// `usage::measure`), for information only (quotas count fuel, never time): not
    /// deterministic, so never compared between replicas, only carried. Named `wall_ms`
    /// in stored entries, so the name stays.
    pub wall_ms: u64,
    pub writes: u32,
    pub bytes_written: u64,
    pub events: u32,
    /// The run's call units ([`crate::usage::write_units`]), set by its leader once the cluster
    /// version brings `Feature::CallUnits`; 0 before. Apply adds them and never works them out,
    /// so replicas agree whatever unit sizes their builds hold.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub call_units: u64,
}

/// One UTC day of an app's usage: the sum of the [`RunUsage`] of the entries
/// stamped that day, and how many runs (`init`, calls, ticks, action attempts, and calls and
/// ticks that timed out) they were.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DayUsage {
    pub runs: u64,
    pub fuel: u64,
    pub wall_ms: u64,
    pub writes: u64,
    pub bytes_written: u64,
    pub events: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub call_units: u64,
}

impl DayUsage {
    /// Adds one run's usage.
    pub fn add_run(&mut self, u: &RunUsage) {
        self.runs = self.runs.saturating_add(1);
        self.fuel = self.fuel.saturating_add(u.fuel);
        self.wall_ms = self.wall_ms.saturating_add(u.wall_ms);
        self.writes = self.writes.saturating_add(u64::from(u.writes));
        self.bytes_written = self.bytes_written.saturating_add(u.bytes_written);
        self.events = self.events.saturating_add(u64::from(u.events));
        self.call_units = self.call_units.saturating_add(u.call_units);
    }

    /// Adds another day's (or app's) totals.
    pub fn add(&mut self, o: &Self) {
        self.runs = self.runs.saturating_add(o.runs);
        self.fuel = self.fuel.saturating_add(o.fuel);
        self.wall_ms = self.wall_ms.saturating_add(o.wall_ms);
        self.writes = self.writes.saturating_add(o.writes);
        self.bytes_written = self.bytes_written.saturating_add(o.bytes_written);
        self.events = self.events.saturating_add(o.events);
        self.call_units = self.call_units.saturating_add(o.call_units);
    }
}

/// Milliseconds in a UTC day.
pub const DAY_MS: u64 = 86_400_000;

/// Days an ended job's slimmed row is kept.
const DEFAULT_RESULT_DAYS: u32 = 7;
/// The least time between two sweeps of an app.
pub const SWEEP_EVERY_MS: u64 = 15 * 60 * 1000;
/// The least time between two sweeps while ended jobs are left to release.
pub const RELEASE_EVERY_MS: u64 = 60 * 1000;

/// How many UTC days an app's usage book keeps: the newest entry's day and the 30
/// before it.
pub const USAGE_DAYS: u64 = 31;

/// The UTC day (days since 1970-01-01) of `ms` milliseconds since the epoch.
#[must_use]
pub fn utc_day(ms: u64) -> u64 {
    ms / DAY_MS
}

/// `day` (days since 1970-01-01) as `YYYY-MM-DD`, proleptic Gregorian.
#[must_use]
pub fn utc_date(day: u64) -> String {
    // Howard Hinnant's civil_from_days, for days on or after the epoch.
    let z = day + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The name a trap kind has on the wire, which clients match on.
#[must_use]
pub fn trap_name(kind: host::TrapKind) -> &'static str {
    match kind {
        host::TrapKind::OutOfFuel => "OutOfFuel",
        host::TrapKind::Timeout => "Timeout",
        host::TrapKind::Cancelled => "Cancelled",
        host::TrapKind::Unavailable => "Unavailable",
        host::TrapKind::OutOfMemory => "OutOfMemory",
        host::TrapKind::StackOverflow => "StackOverflow",
        host::TrapKind::Fault => "Fault",
        host::TrapKind::HostDenied => "HostDenied",
    }
}

impl Outcome {
    /// A trap of `kind`: no diff, no events.
    #[must_use]
    pub fn trap(kind: host::TrapKind, detail: &str) -> Self {
        Self {
            status: Status::Trap,
            error: json!({ "kind": trap_name(kind), "detail": detail }),
            ..Self::default()
        }
    }

    /// The engine's outcome in the log's shape. Any status but `Ok` drops the diff
    /// and the events (the host core already did); a result or event that is not
    /// JSON is a `Fault`, and nothing of it is applied. The run's log lines are dropped.
    #[must_use]
    pub fn from_host(out: host::Outcome) -> Self {
        let measured = out.usage;
        let http = out.http.into_iter().map(HttpRecord::from).collect();
        let files = out.new_files;
        let joined = out.joined;
        let stream = out.stream;
        let (starts, cancels) = (out.compute_starts, out.compute_cancels);
        let job_changes = out.job_changes;
        let mut outcome = match out.status {
            host::Status::Ok => Self::ok(out.result, out.diff, out.events, out.xcalls, out.actions),
            host::Status::AppError { code, message } => Self {
                status: Status::AppError,
                error: json!({
                    "code": code,
                    "fields": serde_json::from_str::<Value>(&message).unwrap_or(Value::String(message)),
                }),
                ..Self::default()
            },
            host::Status::Trap { kind, detail } => Self::trap(kind, &detail),
        };
        outcome.http = http;
        if outcome.status == Status::Ok {
            outcome.files = files.into_iter().map(FileMark::from).collect();
            outcome.joins = (joined.into_iter())
                .map(|j| JoinMark {
                    id: j.id,
                    parts: j.parts,
                })
                .collect();
            outcome.compute_starts = starts.into_iter().map(ComputeStart::from).collect();
            outcome.compute_cancels = cancels;
            outcome.job_changes = job_changes.into_iter().map(Into::into).collect();
            outcome.stream = stream.into_iter().map(|p| (p.id, p.range)).collect();
        }
        outcome.usage = RunUsage {
            fuel: measured.fuel,
            wall_ms: u64::try_from(measured.cpu.as_millis()).unwrap_or(u64::MAX),
            writes: measured.writes,
            bytes_written: outcome
                .diff
                .iter()
                .map(|w| (w.key.0.len() + w.value.as_ref().map_or(0, |v| v.0.len())) as u64)
                .sum(),
            events: u32::try_from(outcome.events.len()).unwrap_or(u32::MAX),
            call_units: 0,
        };
        // 0: the engine never instantiated the module (not prepared, or its initial memory
        // refused), which bills the declared memory as a run it never started.
        outcome.peak_memory = (measured.peak_memory > 0).then_some(measured.peak_memory);
        outcome
    }

    /// `self` replaced by a `HostDenied` trap (an entry over the log's 1 MiB cap): nothing
    /// of it applies, but the run's cost stays on the entry
    /// ([Node limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)).
    #[must_use]
    pub fn denied(&self, detail: &str) -> Self {
        Self {
            usage: RunUsage {
                bytes_written: 0,
                events: 0,
                // Units already set were for bytes this entry no longer writes.
                call_units: match self.usage.call_units {
                    0 => 0,
                    _ => crate::usage::write_units(self.usage.fuel, 0),
                },
                ..self.usage
            },
            peak_memory: self.peak_memory,
            ..Self::trap(host::TrapKind::HostDenied, detail)
        }
    }

    fn ok(
        result: Vec<u8>,
        diff: Vec<host::Write>,
        events: Vec<host::Event>,
        xcalls: Vec<host::Xcall>,
        actions: Vec<host::ActionStart>,
    ) -> Self {
        let result = if result.is_empty() {
            Value::Null
        } else {
            match serde_json::from_slice(&result) {
                Ok(v) => v,
                Err(_) => return Self::trap(host::TrapKind::Fault, "result is not JSON"),
            }
        };
        let mut out = Vec::with_capacity(events.len());
        for e in events {
            let Ok(data) = serde_json::from_slice(&e.data) else {
                return Self::trap(host::TrapKind::Fault, "event data is not JSON");
            };
            out.push(EventOut {
                kind: e.name,
                data,
                audience: crate::types::audience_of(e.audience),
                visitor: None,
            });
        }
        let mut sent = Vec::with_capacity(xcalls.len());
        for x in xcalls {
            let args = if x.args.is_empty() {
                Value::Null
            } else {
                let Ok(args) = serde_json::from_slice(&x.args) else {
                    return Self::trap(host::TrapKind::Fault, "xcall args are not JSON");
                };
                args
            };
            sent.push(XcallOut {
                refs: x.refs,
                app: x.app,
                method: x.method,
                args,
                on_behalf_of: None,
                declared: None,
                budget: None,
            });
        }
        let mut started = Vec::with_capacity(actions.len());
        for a in actions {
            let args = if a.args.is_empty() {
                Value::Null
            } else {
                let Ok(args) = serde_json::from_slice(&a.args) else {
                    return Self::trap(host::TrapKind::Fault, "action args are not JSON");
                };
                args
            };
            started.push(ActionOut {
                id: a.id,
                method: a.method,
                args,
            });
        }
        Self {
            status: Status::Ok,
            result,
            error: Value::Null,
            diff: diff
                .into_iter()
                .map(|w| Write {
                    key: Bytes(w.key),
                    value: w.value.map(Bytes),
                })
                .collect(),
            events: out,
            usage: RunUsage::default(),
            xcalls: sent,
            actions: started,
            http: Vec::new(),
            files: Vec::new(),
            joins: Vec::new(),
            stream: Vec::new(),
            compute_starts: Vec::new(),
            compute_cancels: Vec::new(),
            job_changes: Vec::new(),
            keep_queue: false,
            peak_memory: None,
        }
    }

    /// Whether the run hit its wall-clock deadline: the app's own doing, so what it used is
    /// charged (`ComponentCmd::UnloggedRun`), unlike a run the node could not serve.
    #[must_use]
    pub fn timed_out(&self) -> bool {
        self.status == Status::Trap && self.error["kind"] == trap_name(host::TrapKind::Timeout)
    }

    /// Whether the run hit its wall-clock deadline or the node could not serve it (no
    /// instance, memory or file bytes): never logged, the idempotency key not spent.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        self.status == Status::Trap
            && [host::TrapKind::Timeout, host::TrapKind::Unavailable]
                .into_iter()
                .any(|kind| self.error["kind"] == trap_name(kind))
    }
}

impl From<host::NewFile> for FileMark {
    fn from(file: host::NewFile) -> Self {
        Self {
            id: file.id,
            size: file.size,
            sha256: Bytes(file.sha256),
            segments: file.segments.iter().map(|s| hex::encode(s.hash)).collect(),
            content_type: file.content_type,
        }
    }
}

/// A call as recorded in the log.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallEntry {
    pub method: String,
    pub args: Value,
    pub caller: Caller,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// The passkey assertion that approved this call, for confirm methods.
    #[serde(default)]
    pub consent: Option<Value>,
    /// The entry timestamp the run saw as its clock, never earlier than the previous entry's
    /// ([Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness)).
    pub ts_ms: u64,
    /// The index of the app's last entry when the leader ran it
    /// (`AppState::last_index`); `apply` refuses it on any other state.
    pub base_index: u64,
    /// The leader's term and per-term execution counter the run's unique ids
    /// (`<term>.<seq>.<n>`) were made from.
    pub id_term: u64,
    pub id_seq: u64,
    pub outcome: Outcome,
    /// A delivered xcall: which message of which source app it is, which the target's
    /// per-source watermark deduplicates
    /// ([Deduplication](https://calimero-network.github.io/core/protocol/xcall/#deduplication)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xcall: Option<XcallFrom>,
    /// A job's delivered file: which job and delivery it is. Only it reaches the job delivery method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<job_deliveries::DeliveryFrom>,
    /// The digest of the app's state the leader ran it on (`calimero_log::StateTx::digest`,
    /// hex), as it is built ahead of the entries before it: `apply` refuses it (`conflict`) on a state of any other digest, so a call is never
    /// applied on a state it did not run on, whatever happened to the entries before it.
    /// ([Write path](https://calimero-network.github.io/core/protocol/write-path/))
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_digest: Option<String>,
    /// The call's byte body when the app did not hold it yet and the run ended `Ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<CallBody>,
    /// The refs an xcall delivered that the app did not hold yet, when the run ended `Ok`: each
    /// is recorded as the app's own and charged, naming the sending app as its uploader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub received: Vec<CallBody>,
    /// The SHA-256 of the byte body the call came with, hex, whatever came of it: its idempotency
    /// record keeps it, so a spent key answers only the body it was spent on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_hash: Option<String>,
    /// The files the call's run opened for a caller outside the organization, which `apply` logs
    /// as one egress row with the entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egressed: Option<Egressed>,
    /// The apps the files its run opened were received from, when it opened any and its answer
    /// carries app data: the idempotency record keeps them, so a replay is judged on the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<Vec<String>>,
    /// The leader read the key's retention class past its `page:` prefix: set only once the
    /// cluster version brings `Feature::PageKeyRetention`, so every replica classes the key alike.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub page_key: bool,
    /// The entry was written under the logged version that brings `Feature::CallEgressRows`, so
    /// its record says what the run opened; an unset mark is an entry from before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub judged: bool,
    /// The entry was written under the logged version that brings `Feature::RingReplayEvents`:
    /// a `node:` key's record keeps where the call's events sit in the event ring, not a copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ring_events: bool,
    /// The byte limit the app's event ring takes, while its state holds another: set only once
    /// the cluster version brings `Feature::EventByteBudget`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_budget: Option<u64>,
    /// The app a person's call came through (`CallRequest::via`), as the leader ran it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// The budget the caller stated for the compute this call starts (`CallRequest::max_usage`),
    /// as the leader ran it; no xcall the call sends carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_usage: Option<budget::Units>,
}

/// The files a call opened, as its egress row keeps them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Egressed {
    /// The first [`blobs::MAX_EGRESS_ROW_REFS`] distinct files, hex.
    pub refs: Vec<String>,
    pub ref_count: u64,
    pub bytes: u64,
}

/// Whether an egress or export row naming `refs` (distinct hex file ids) for `by` is kept.
pub(crate) fn stream_row_fits(refs: &[String], by: &str) -> bool {
    let distinct: BTreeSet<_> = refs.iter().collect();
    !refs.is_empty()
        && distinct.len() == refs.len()
        && refs.iter().all(|r| parse_hex32(r).is_some())
        && by.len() <= blobs::MAX_EGRESS_BY_BYTES
}

/// A timer tick as recorded in the log
/// ([Timers](https://calimero-network.github.io/core/protocol/execution/#timers)).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TickEntry {
    /// The timer method's ABI name.
    pub timer: String,
    /// The slot: `install_ts_ms + k · interval`.
    pub scheduled_ms: u64,
    /// The timer's last applied slot when the leader ran the tick.
    #[serde(default)]
    pub previous_ms: Option<u64>,
    /// The entry timestamp (the app's clock, which never goes backwards), at or after the slot.
    pub ts_ms: u64,
    pub base_index: u64,
    /// The ids the tick ran with, as for a call.
    pub id_term: u64,
    pub id_seq: u64,
    pub outcome: Outcome,
    /// As [`CallEntry::event_budget`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_budget: Option<u64>,
}

/// The entry format this release writes, and the only one it reads ([`entry_format`]): a
/// one-byte marker, then the command as CBOR (`crate::stored::entry`), adjacently tagged
/// (`{ "op", "args" }`, its name first) so it decodes in one pass. Format 1 is the last that
/// carried the pipeline engine's commands, and it is not read: the release candidates' entries
/// (JSON, `{` first, and marker 3) and format 1 each stop the group, as any format this
/// release does not read does. A
/// change to what an entry holds that a replica on the release before cannot apply as the
/// leader meant it raises it, as a gated rollout or a declared cutover
/// ([Format versions](https://calimero-network.github.io/core/protocol/storage/#format-versions)).
pub const ENTRY_FORMAT: u32 = 2;
// The marker is one byte: a CBOR unsigned integer below 24.
const _: () = assert!(ENTRY_FORMAT < 24);

/// The format of a component entry, read from its first byte without decoding the entry: an
/// entry starts with its format, a CBOR unsigned integer below 24. `None` for anything else (a
/// release candidate's JSON entry starts with `{`).
#[must_use]
pub fn entry_format(command: &[u8]) -> Option<u32> {
    match *command.first()? {
        n @ 0..=23 => Some(u32::from(n)),
        _ => None,
    }
}

/// A component log entry as the bytes it is logged as: the [`ENTRY_FORMAT`] marker, then the
/// command as CBOR.
///
/// Every field of a `ComponentCmd` is a string, an integer, a boolean, a JSON value, bytes,
/// or a list, option or string- or integer-keyed map of those, none of which holds a NaN (a
/// JSON value cannot), so it always encodes. The fallback this replaces (`unwrap_or_default`)
/// would have logged an empty entry that every replica skips as undecodable, losing the
/// command without a trace.
#[must_use]
pub fn encode_entry(cmd: &ComponentCmd) -> Vec<u8> {
    // SAFETY: guaranteed by the shape stated above.
    let body = crate::stored::entry(cmd).expect("a component log entry always encodes");
    let mut out = Vec::with_capacity(1 + body.len());
    out.push(ENTRY_FORMAT as u8);
    out.extend_from_slice(&body);
    out
}

/// The command of an entry of this release's [`ENTRY_FORMAT`]; `None` for any other entry.
fn entry_body(command: &[u8]) -> Option<&[u8]> {
    (entry_format(command) == Some(ENTRY_FORMAT)).then(|| &command[1..])
}

/// The command a component log entry holds.
///
/// # Errors
/// When it is not an entry of [`ENTRY_FORMAT`], or does not decode.
pub fn decode_entry(command: &[u8]) -> Result<ComponentCmd, calimero_cbor::Error> {
    let body = entry_body(command).ok_or_else(|| {
        calimero_cbor::Error::Custom(format!(
            "an entry of format {:?}, not {ENTRY_FORMAT}",
            entry_format(command)
        ))
    })?;
    crate::stored::read(body)
}

/// A component app's entries. Their `op` names are not a wasmer app's
/// (`app::AppCmd`), so neither executor's entries decode as the other's. Their format is
/// [`ENTRY_FORMAT`], which also covers what they carry ([`Outcome`], [`FileMark`]): the name
/// first, then its fields under `args`, so a replica decodes an entry in one pass.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "camelCase")]
pub enum ComponentCmd {
    /// The first entry: `init` ran. It also records the executor.
    #[serde(rename = "componentInit")]
    Init {
        bundle: String,
        /// The compute component shipped with `bundle`, if any.
        #[serde(default)]
        compute_bundle: Option<String>,
        /// The bundle's `#[app::job_delivery]` method, if any: only a delivery reaches it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job_delivery: Option<String>,
        base_index: u64,
        ts_ms: u64,
        /// The ids `init` ran with, as for a call.
        id_term: u64,
        id_seq: u64,
        outcome: Box<Outcome>,
    },
    #[serde(rename = "componentCall")]
    Call(Box<CallEntry>),
    /// A timer tick, run by the leader as `System` for the slot
    /// `scheduled_ms`. Applied only if that slot is later than the timer's last
    /// applied one; then recorded whatever its status (a failed tick counts as
    /// applied). A tick that timed out is never proposed.
    #[serde(rename = "componentTick")]
    Tick(Box<TickEntry>),
    /// Switch to a new bundle, code only: an upgrade that names a migration is
    /// refused (`MigrationsNotSupported`). The bundle is a component too: an upgrade across
    /// executors is refused before it is proposed.
    #[serde(rename = "componentUpgrade")]
    Upgrade {
        bundle: String,
        /// The compute component shipped with `bundle`, if any.
        #[serde(default)]
        compute_bundle: Option<String>,
        /// The bundle's `#[app::job_delivery]` method, if any: only a delivery reaches it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job_delivery: Option<String>,
        base_index: u64,
        /// The restore point taken for it (`Feature::NamedRestorePoints`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore_point: Option<RestorePointFile>,
        /// The entry timestamp, beside a `restore_point`.
        #[serde(default, skip_serializing_if = "is_zero")]
        ts_ms: u64,
    },
    /// An uploaded file (its ciphertext is on the replicas already): the app holds it, idle
    /// until a value refers to it ([`blobs`]). The node's own command, built when a call's body is kept.
    #[serde(rename = "componentFile")]
    File {
        mark: FileMark,
        /// The entry timestamp: its idle time starts here.
        ts_ms: u64,
        /// The request's idempotency key: a retry of a committed command replays its answer.
        #[serde(default)]
        key: Option<String>,
        /// The authenticated account that uploaded it.
        #[serde(default)]
        uploader: Option<String>,
    },
    /// The owner or an admin turned the app's bytes egress on or off, with a passkey: the node's
    /// own command, built by the API after judging who may.
    #[serde(rename = "componentBytesEgress")]
    BytesEgress {
        on: bool,
        /// `account:<id>` of the person.
        by: String,
        /// The app's `egress_epoch` when the switch was set.
        #[serde(default)]
        epoch: u64,
        ts_ms: u64,
    },
    /// A stream started to a caller outside the owner and the organization's members: the
    /// node's own command, built by the stream's route.
    #[serde(rename = "componentEgressed")]
    Egressed {
        refs: Vec<String>,
        by: String,
        bytes: u64,
        ts_ms: u64,
    },
    /// An owner or a member exported files of the app: the node's own command, built by the
    /// export's route.
    #[serde(rename = "componentExported")]
    Exported {
        refs: Vec<String>,
        /// How many files left, of which `refs` names the first.
        #[serde(default)]
        ref_count: u64,
        /// Set for the whole app's export, which names its state first.
        #[serde(default)]
        whole: bool,
        by: String,
        bytes: u64,
        ts_ms: u64,
    },
    /// Applies as nothing: committed through the leader to settle which earlier entries stand.
    /// The app's owner set its own value of a secret its release declares (`PUT
    /// /apps/{app}/secrets/{name}`): the node's own command, built by the API after judging
    /// who may and that the name is declared.
    #[serde(rename = "componentSecretSet")]
    SecretSet {
        name: String,
        secret: InstanceSecret,
    },
    /// The owner removed its value: the operator's applies again.
    #[serde(rename = "componentSecretClear")]
    SecretClear { name: String },
    #[serde(rename = "componentBarrier")]
    Barrier,
    /// An action's attempt timed out (`retry`: it runs again after a backoff), or the action
    /// ended: done, or failed
    /// with `failed`'s reason.
    #[serde(rename = "componentActionEnd")]
    ActionEnd {
        id: String,
        #[serde(default)]
        failed: Option<String>,
        #[serde(default)]
        retry: bool,
        ts_ms: u64,
        /// The attempt that ended (`ActionRecord::attempts` when it started): an end of an
        /// attempt the action is past (another leader logged it first) applies as nothing.
        /// Absent in an entry an earlier release logged, which applied whichever came.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        /// What the attempt cost, measured by the leader that ran it: applied, it goes into
        /// the usage book as one run. Absent where the attempt never ran (its method is
        /// gone), where the node could not serve it (`Unavailable`), and in an entry an
        /// earlier release logged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<RunUsage>,
    },
    /// A call or tick the leader ran that hit its wall-clock deadline: not logged as a call, so nothing of it applies, but what it used goes into the usage book
    /// as one run, so the developer's daily fuel cap counts it
    /// ([#4736](https://github.com/calimero-network/core/issues/4736)). Logged after the run,
    /// by the leader that ran it.
    #[serde(rename = "componentUnloggedRun")]
    UnloggedRun { ts_ms: u64, usage: RunUsage },
    /// The leader finished with the outbox's head message: delivered, or
    /// dead-lettered with `dead`'s reason
    /// ([Retries and dead letters](https://calimero-network.github.io/core/protocol/xcall/#retries-and-dead-letters)).
    #[serde(rename = "componentXcallDone")]
    XcallDone {
        seq: u64,
        #[serde(default)]
        dead: Option<String>,
        ts_ms: u64,
    },
    /// A job's delivery ended without a call of the app's method logged: dead-lettered with `code`.
    #[serde(rename = "componentJobDeliveryDone")]
    JobDeliveryDone {
        job: String,
        index: u32,
        code: String,
        ts_ms: u64,
    },
    /// The app's owner cancels its running `job` (the node's own command, from the cancel route).
    #[serde(rename = "componentJobCancel")]
    JobCancel { job: String, ts_ms: u64 },
    /// The app was handed to `owner`: each running job submitted under another owner ends
    /// cancelled `APP_TRANSFERRED` (the node's own command, after the transfer).
    #[serde(rename = "componentJobsTransferred")]
    JobsTransferred { owner: String, ts_ms: u64 },
    /// The app's state was just restored from a backup into this group (the
    /// seed's first entry after it, `crate::node::restore`): ids continue past
    /// every term the restored state carries ([`ComponentHead::id_term_base`]).
    #[serde(rename = "componentRestored")]
    Restored {
        /// The old group's log index the backup was taken at.
        from_index: u64,
    },
    /// The leader collected the bytes of blobs the app forgot (idle past their time):
    /// they leave the queue.
    #[serde(rename = "componentBlobsCollected")]
    BlobsCollected { ids: Vec<String> },
    /// The leader's timer: releases what the
    /// [file retention rules](https://calimero-network.github.io/core/protocol/blobs/#files-of-component-apps)
    /// say is due at `ts_ms`, so an app nothing else writes to still expires its files.
    #[serde(rename = "componentSweep")]
    Sweep { ts_ms: u64 },
    /// The leader assigned a run to a job node. Applies to an active run whatever else was
    /// logged since (see [`AttemptEntry`]).
    #[serde(rename = "computeAttempt")]
    ComputeAttempt(Box<AttemptEntry>),
    /// A run's end, with the outcome of its result method. The first valid one wins.
    #[serde(rename = "computeFinal")]
    ComputeFinal(Box<FinalEntry>),
}

impl ComponentCmd {
    /// Whether `command` is a component's `init` entry, which is what decides an
    /// app group's executor before anything else applied.
    #[must_use]
    pub fn is_init(command: &[u8]) -> bool {
        Self::is_op(command, "componentInit")
    }

    /// Whether `command` holds a secret value.
    pub(crate) fn sets_secret(command: &[u8]) -> bool {
        Self::is_op(command, "componentSecretSet")
    }

    fn is_op(command: &[u8], op: &str) -> bool {
        #[derive(Deserialize)]
        struct Op {
            op: String,
        }
        entry_body(command)
            .and_then(|b| crate::stored::read::<Op>(b).ok())
            .is_some_and(|o| o.op == op)
    }

    /// Whether `command` is any component entry: before the group's state names an
    /// executor, a component's entry (its `init`, or an upgrade taken while its
    /// init had not applied) is what names it.
    #[must_use]
    pub fn is_component(command: &[u8]) -> bool {
        #[derive(Deserialize)]
        struct Op {
            op: String,
        }
        entry_body(command)
            .and_then(|b| crate::stored::read::<Op>(b).ok())
            .is_some_and(|o| o.op.starts_with("component"))
    }
}

/// What `apply` answers for a component's entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub index: u64,
    pub status: Status,
    pub result: Value,
    pub error: Value,
    pub events: Vec<EventOut>,
    /// The entry was built on a state that was no longer current; nothing changed.
    #[serde(default)]
    pub conflict: bool,
    /// The run is retryable (wall clock or node unavailable): nothing was logged; answered
    /// `503 TIMEOUT`.
    #[serde(default)]
    pub timeout: bool,
}

impl Applied {
    /// An answer for a run that was not logged.
    #[must_use]
    pub fn unlogged(index: u64, outcome: Outcome) -> Self {
        Self {
            index,
            timeout: outcome.is_retryable(),
            status: outcome.status,
            result: outcome.result,
            error: outcome.error,
            events: Vec::new(),
            conflict: false,
        }
    }

    fn conflict(index: u64, detail: &str) -> Self {
        Self {
            index,
            status: Status::Trap,
            result: Value::Null,
            error: json!({ "kind": "Conflict", "detail": detail }),
            events: Vec::new(),
            conflict: true,
            timeout: false,
        }
    }
}

/// A component call's idempotency record: its answer, and when it expires (24 hours of
/// entry time for a caller's key, 10 minutes for a `node:` key;
/// [Idempotency](https://calimero-network.github.io/core/protocol/write-path/#idempotency)).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdemRecord {
    applied: Applied,
    expires_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_hash: Option<String>,
    /// The call the key was spent on ([`call_hash`]): a retry answers the recorded answer only
    /// for the same method and arguments. Absent on a node command's record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    call_hash: Option<String>,
    /// The apps the files the call's run opened came from, and whether its entry carried their
    /// egress row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    logged: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    judged: bool,
    /// Where the answer's events sit in the app's event ring, when the record keeps that and not
    /// a copy of them (`applied.events` is then empty): a `node:` key's record of an entry marked
    /// `ring_events`. A replay reads them back from the ring
    /// ([Idempotency](https://calimero-network.github.io/core/protocol/write-path/#idempotency)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ring: Option<RingSpan>,
}

/// A run of events in the app's event ring: the first's position and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RingSpan {
    first: u64,
    count: u32,
}

/// What an idempotency key was spent on: the answer, the byte body's hash, the call's
/// ([`call_hash`]) and the apps its run's files came from.
#[derive(Clone, Debug)]
pub struct Spent {
    pub applied: Applied,
    pub body_hash: Option<String>,
    pub call_hash: Option<String>,
    pub opened: Option<Vec<String>>,
    pub logged: bool,
    pub judged: bool,
}

/// The hash a call's idempotency record keeps of its method and arguments (as the guest takes
/// them, `crate::node::args_bytes`), hex: a key spent on one call answers no other.
#[must_use]
pub fn call_hash(method: &str, args: &Value) -> String {
    let mut bytes = Vec::with_capacity(method.len() + 1);
    bytes.extend_from_slice(method.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(&crate::node::args_bytes(args));
    hex::encode(calimero_identity::sha256(&bytes))
}

/// Where a component's idempotency records live (kept and expired by `crate::idempotency`).
const IDEM_ROWS: idempotency::Rows = idempotency::Rows {
    tag: rows::CIDEM,
    ring: rows::corder,
};

/// `(expires_ms, index)` of a stored component record.
fn stamps(raw: &[u8]) -> Option<(u64, u64)> {
    crate::stored::read::<IdemRecord>(raw)
        .ok()
        .map(|r| (r.expires_ms, r.applied.index))
}

/// An app's stored keys and values, shared between the machine and the runs reading it.
///
/// A persistent ordered map: a clone is O(1) and shares every node, and a
/// write to a version a run still reads copies only the path to the key it
/// changes, O(log n), never the whole state. Iterated and ranged in key order,
/// as a `BTreeMap` is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kv(imbl::OrdMap<Vec<u8>, Vec<u8>>);

impl std::ops::Deref for Kv {
    type Target = imbl::OrdMap<Vec<u8>, Vec<u8>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Kv {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl FromIterator<(Vec<u8>, Vec<u8>)> for Kv {
    fn from_iter<I: IntoIterator<Item = (Vec<u8>, Vec<u8>)>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl host::StateView for Kv {
    fn get(&self, key: &[u8], _cached: bool) -> Result<Option<Vec<u8>>, host::ReadFault> {
        Ok(self.0.get(key).cloned())
    }

    fn range<'s>(
        &'s self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        _cached: bool,
    ) -> host::Entries<'s> {
        use std::ops::Bound;
        // `[start, end)`, an empty `end` unbounded, as `StateView` says; an empty
        // range when `start >= end` (which `OrdMap::range` would panic on).
        let bounds: (Bound<&[u8]>, Bound<&[u8]>) = if end.is_empty() {
            (Bound::Included(start), Bound::Unbounded)
        } else if start < end {
            (Bound::Included(start), Bound::Excluded(end))
        } else {
            return Box::new(std::iter::empty());
        };
        let iter = self
            .0
            .range::<_, [u8]>(bounds)
            .map(|(k, v)| Ok((k.clone(), v.clone())));
        if reverse {
            Box::new(iter.rev())
        } else {
            Box::new(iter)
        }
    }
}

/// Whether `n` is zero: a field serde leaves out then.
const fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[allow(dead_code)] // skips a zero count in a serialized record
const fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// The last switch of an app's group to other code, kept so that an upgrade whose answer was lost
/// is recorded later with the restore point taken before it
/// ([Restore points and undo](https://calimero-network.github.io/core/protocol/upgrades/#restore-points-and-undo)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Switched {
    /// The code it left.
    pub bundle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_bundle: Option<String>,
    pub restore_point: RestorePointFile,
    /// The switch's entry timestamp.
    pub ts_ms: u64,
}

/// A component's host records, outside the keys the app sees, kept in the group's `Head`,
/// so a snapshot carries them like every other row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentHead {
    /// The newest entry timestamp applied: the next entry is stamped after it, and
    /// views see it
    /// ([Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness)).
    #[serde(default)]
    pub last_ts_ms: u64,
    /// The timestamp of the newest entry that wrote the app's data: a
    /// call that applied with a diff or files, or an uploaded blob or file
    /// the app took. The leader stamps it into the entry, so every replica
    /// keeps the same one. Zero before the first write, and in a state
    /// written before it was kept, which then reads and writes as it did.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub last_write_ms: u64,
    /// The highest `(id_term, id_seq)` any logged run carried, conflicted ones
    /// included: a node leading the same term again after a
    /// restart continues after it instead of reusing an id.
    #[serde(default)]
    pub last_id: (u64, u64),
    /// What the leader adds to its Raft term to make a run's `id_term`: a
    /// state restored from a backup into a new group (`componentRestored`)
    /// carries ids made in the old group's terms, and the new group's terms
    /// start again at 1, so its ids continue past the highest term restored.
    /// Zero for a group never restored, and left out then.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub id_term_base: u64,
    /// The timestamp of the applied `init` entry: timer slots are aligned to it.
    #[serde(default)]
    pub install_ts_ms: u64,
    /// The compute component of the release the group's bundle ships in, set with `bundle` by
    /// the same entry, so the pair never mixes releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_bundle: Option<String>,
    /// The running bundle's `#[app::job_delivery]` method, set with `bundle` by the same entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_delivery: Option<String>,
    /// The switch to `bundle`, if it named its restore point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switched: Option<Switched>,
    /// Each timer's last applied slot: a tick for it or an earlier one changes nothing.
    #[serde(default)]
    pub timers: BTreeMap<String, u64>,
    /// The idempotency keys of each class (caller, `node:`) in the order they were
    /// recorded.
    #[serde(default)]
    pub idempotency: [idempotency::Ring; 2],
    /// Blobs the app forgot (idle past their time) whose bytes the leader has yet to
    /// collect, hex; at most [`MAX_COLLECT_QUEUE`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collect: Vec<String>,
    /// The plaintext bytes of the files among `collect`, which the quota releases once the
    /// leader's `BlobsCollected` entry applies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub collect_files: BTreeMap<String, u64>,
    /// The xcall outbox, dead letters and the watermarks of the apps that send here.
    #[serde(default)]
    pub xcall: XcallHead,
    /// The actions started and not ended.
    #[serde(default)]
    pub actions: ActionsHead,
    /// The ids of the app's runs that are queued or running (at most `MAX_ACTIVE_RUNS`); a job's
    /// runs are in `jobRuns` alone.
    #[serde(default)]
    pub active_runs: BTreeSet<String>,
    /// The app's last finished runs, oldest first; their records are kept until they leave it.
    #[serde(default)]
    pub finished_runs: VecDeque<String>,
    /// The ids of the jobs that are open (at most `MAX_OPEN_JOBS`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub open_jobs: BTreeSet<String>,
    /// The timestamp of the last applied `componentSweep`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub last_sweep_ms: u64,
    /// The app's usage book: the summed [`RunUsage`] of its applied `init`,
    /// calls, ticks, action attempts and calls and ticks that timed out, per UTC day of their
    /// entry timestamps ([`utc_day`]).
    /// Outside the app's keyspace; a snapshot carries it with the rest of the
    /// head.
    #[serde(default, skip_serializing_if = "UsageBook::is_empty")]
    pub usage: UsageBook,
}

/// An app's usage per UTC day ([`utc_day`]): what the head keeps, what a replica
/// answers a peer, and what the API reads. On the wire, a map from the day number
/// to its [`DayUsage`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UsageBook(BTreeMap<u64, DayUsage>);

impl UsageBook {
    /// The usage of UTC day `day` (zero if nothing ran).
    #[must_use]
    pub fn on(&self, day: u64) -> DayUsage {
        self.0.get(&day).copied().unwrap_or_default()
    }

    /// Whether no day has any usage.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds a run's usage to the day of its entry timestamp, then lets go of the
    /// days more than [`USAGE_DAYS`] before the earlier of that day and the day
    /// after the newest one the book held. One entry stamped far ahead (a leader
    /// with a wrong app-time offset) so never erases the real days; after a real
    /// gap, the next entry finishes pruning. Every replica does this from the
    /// entries alone, so their books are the same.
    pub fn note(&mut self, ts_ms: u64, usage: &RunUsage) {
        self.add_on(ts_ms, |day| day.add_run(usage));
    }

    /// Adds the call units of a compute run's result method, which is no run of the book:
    /// nothing for an entry that carries none, so one logged before replays as it did.
    pub fn note_units(&mut self, ts_ms: u64, units: u64) {
        if units > 0 {
            self.add_on(ts_ms, |day| {
                day.call_units = day.call_units.saturating_add(units);
            });
        }
    }

    fn add_on(&mut self, ts_ms: u64, add: impl FnOnce(&mut DayUsage)) {
        let day = utc_day(ts_ms);
        let anchor = self
            .0
            .keys()
            .next_back()
            .map_or(day, |newest| day.min(newest.saturating_add(1)));
        add(self.0.entry(day).or_default());
        let oldest = anchor.saturating_sub(USAGE_DAYS - 1);
        self.0.retain(|d, _| *d >= oldest);
    }

    /// How many days the book holds.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl ComponentHead {
    /// An entry stamped `ts_ms` wrote the app's data.
    pub fn note_write(&mut self, ts_ms: u64) {
        self.last_write_ms = self.last_write_ms.max(ts_ms);
    }
}

/// A component app's state on a replica: its host records, and its storage in
/// memory (the rows on disk are the durable copy).
#[derive(Clone, Debug, Default)]
pub struct ComponentState {
    pub head: ComponentHead,
    /// The app's data, stored keys (generation prefix included). Shared with
    /// running calls and views as their `StateView`. Empty on a node that keeps
    /// records on disk ([`records`]).
    pub kv: Kv,
    /// The blobs the app holds, host records.
    pub blobs: BlobTable,
    /// The node's own records of the app, tables over the group's rows.
    pub tables: tables::AppTables,
}

impl ComponentState {
    /// Read the app's storage and blob rows into memory (after a restart or a snapshot install).
    pub fn load(&mut self, state: &GroupState) -> eyre::Result<()> {
        let mut kv = Kv::default();
        if !state.orders(rows::CKV) {
            state.scan_hidden(rows::CKV, |k, v| {
                let _prev = kv.insert(k.to_vec(), v.to_vec());
                Ok(true)
            })?;
        }
        self.kv = kv;
        self.blobs.load(state)
    }

    /// Forget the blobs idle past their time at `now_ms` and queue their bytes for the
    /// leader to collect.
    fn expire_blobs(&mut self, tx: &mut StateTx<'_>, now_ms: u64) {
        for (id, charged) in self.blobs.expire(tx, now_ms) {
            self.queue_collect(hex::encode(id), charged);
        }
    }

    /// Queue the forgotten blob `id` for the leader to collect, with the quota bytes it held,
    /// added to any `id` still queued; a file's segments are left to every node's sweep.
    pub(super) fn queue_collect(&mut self, id: String, charged: Option<u64>) {
        if let Some(size) = charged {
            let held = self.head.collect_files.entry(id.clone()).or_default();
            *held = held.saturating_add(size);
        }
        if !self.head.collect.contains(&id) {
            self.head.collect.push(id);
        }
        let over = self.head.collect.len().saturating_sub(MAX_COLLECT_QUEUE);
        for dropped in self.head.collect.drain(..over) {
            let _gone = self.head.collect_files.remove(&dropped);
        }
    }
}

/// How many applied ticks `AppMachine::ticks` keeps (feature `testing`).
#[cfg(feature = "testing")]
pub const TICK_RING: usize = 64;

/// One applied tick: its timer, slot and outcome (feature `testing`).
#[cfg(feature = "testing")]
#[derive(Clone, Debug)]
pub struct TickApplied {
    pub timer: String,
    pub scheduled_ms: u64,
    pub applied: Applied,
}

/// Where `caller`'s key `key` is recorded: each credential has keys of its own, so an API key
/// never reads (or spends) a key its account's session or another of its keys spent, and a
/// visitor never one another visitor or link spent.
pub(crate) fn idem_key(caller: &Caller, key: &str) -> String {
    match caller {
        Caller::App { app } => format!("app:{app}|{key}"),
        Caller::System => format!("system|{key}"),
        Caller::Account { account } => format!("account:{account}|{key}"),
        Caller::ApiKey { key: id, account } => format!("apikey:{account}:{id}|{key}"),
        Caller::Visitor { link, key: visitor } => format!("visitor:{link}:{visitor}|{key}"),
        Caller::Public => format!("public|{key}"),
    }
}

impl AppMachine {
    /// The bundle a component's calls and views run, once its `init` applied (it
    /// succeeded, or failed for good). `None` while init is pending, even when an
    /// upgrade taken before it already named a bundle.
    #[must_use]
    pub fn component_bundle(&self) -> Option<String> {
        (self.state.initialized || self.state.init_error.is_some())
            .then(|| self.state.bundle.clone())
            .flatten()
    }

    /// A component's previous answer for this idempotency key, if still remembered.
    #[must_use]
    pub fn component_replay(&self, caller: &Caller, key: &str) -> Option<Applied> {
        self.component_record(caller, key).map(|r| r.applied)
    }

    /// What `key` was spent on, if it was. A `page:` key with no record finds the same caller's
    /// unjudged record under the bare key: a call sent before the class applied wrote it there.
    pub fn component_record(&self, caller: &Caller, key: &str) -> Option<Spent> {
        let group = self.state.kv.group()?;
        let read = |key: &str| {
            let raw = group.get_hidden(rows::CIDEM, idem_key(caller, key).as_bytes())?;
            crate::stored::read::<IdemRecord>(&raw).ok()
        };
        let record = read(key).or_else(|| {
            let bare = key.strip_prefix(idempotency::PAGE_KEY_PREFIX)?;
            read(bare).filter(|r| !r.judged)
        })?;
        let mut applied = record.applied;
        if let Some(span) = record.ring {
            let index = applied.index;
            applied.events = (self.ring_events(span.first, span.count))
                .into_iter()
                .filter(|rec| rec.index == index)
                .map(|rec| EventOut {
                    kind: rec.kind,
                    data: rec.data,
                    audience: rec.audience.unwrap_or(Audience::All),
                    visitor: rec.visitor,
                })
                .collect();
        }
        Some(Spent {
            applied,
            body_hash: record.body_hash,
            call_hash: record.call_hash,
            opened: record.opened,
            logged: record.logged,
            judged: record.judged,
        })
    }

    /// When the record of `key` expires, if it is kept.
    #[must_use]
    pub fn component_expiry(&self, caller: &Caller, key: &str) -> Option<u64> {
        let raw =
            (self.state.kv.group()?).get_hidden(rows::CIDEM, idem_key(caller, key).as_bytes())?;
        stamps(&raw).map(|(expires_ms, _)| expires_ms)
    }

    /// The state a component's run reads: the current version, shared.
    #[must_use]
    pub fn view(&self) -> Arc<dyn host::StateView> {
        match self.records_on_disk() {
            Some(group) => Arc::new(records::DiskRecords(group.records(rows::CKV))),
            None => Arc::new(self.state.component.kv.clone()),
        }
    }

    /// The group, if this node reads its records from disk.
    pub(crate) fn records_on_disk(&self) -> Option<&GroupState> {
        self.state.kv.group().filter(|g| g.orders(rows::CKV))
    }

    /// The blobs a component's run sees: the current records, shared.
    #[must_use]
    pub fn blob_view(&self) -> blobs::Blobs {
        Arc::clone(&self.state.component.blobs.records)
    }

    /// Days an ended job's slimmed row is kept.
    #[must_use]
    pub fn result_days(&self) -> u32 {
        DEFAULT_RESULT_DAYS
    }

    /// Pending action `id`, if it has not ended.
    #[must_use]
    pub fn action_record(&self, id: &str) -> Option<ActionRecord> {
        self.state.component.tables.actions().get(id)
    }

    /// The pending actions, by id.
    #[must_use]
    pub fn pending_actions(&self) -> Vec<ActionRecord> {
        self.state
            .component
            .head
            .actions
            .pending
            .iter()
            .filter_map(|id| self.action_record(id))
            .collect()
    }

    /// An action failed for good (it is not tried again): an `ActionFailed` event to whoever
    /// started it.
    fn action_failed(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        starter: &Caller,
        id: &str,
        method: &str,
        why: &str,
    ) {
        let Some(account) = starter.account() else {
            return;
        };
        self.push_event(
            tx,
            EventRecord {
                index,
                // After any event of the entry's own run.
                seq: u32::MAX,
                kind: "ActionFailed".to_owned(),
                data: json!({ "actionId": id, "method": method, "reason": why }),
                audience: Some(crate::types::Audience::Accounts {
                    accounts: vec![account.to_owned()],
                }),
                caller: Some(account.to_owned()),
                visitor: None,
            },
        );
    }

    /// The outbox's message `seq`, if it is still there.
    #[must_use]
    pub fn outgoing(&self, seq: u64) -> Option<xcall::Outgoing> {
        self.state.component.tables.outbox().get(&seq)
    }

    /// The app's dead letters, oldest first.
    #[must_use]
    pub fn dead_letters(&self) -> Vec<xcall::DeadLetter> {
        self.state
            .component
            .tables
            .dead_letters()
            .values()
            .collect()
    }

    /// The app's xcalls as `GET /apps/{app}/xcalls` reads them from a replica: the
    /// messages waiting in its outbox and its dead letters, oldest first, the first
    /// numbered `dead_first`.
    #[must_use]
    pub fn xcalls_report(&self) -> Value {
        let head = &self.state.component.head.xcall;
        json!(ReplicaXcalls {
            pending: head.pending(),
            dead_first: head.dead_first,
            dead_letters: self.dead_letters(),
        })
    }

    /// Whether `slot` of `timer` was already applied.
    #[must_use]
    pub fn tick_applied(&self, timer: &str, slot: u64) -> bool {
        self.state
            .component
            .head
            .timers
            .get(timer)
            .is_some_and(|last| *last >= slot)
    }

    fn apply_component_outcome(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        base_index: u64,
        ts_ms: u64,
        outcome: &Outcome,
        (acting, body, received, taint): (
            jobs::Acting<'_>,
            Option<&CallBody>,
            &[CallBody],
            &[String],
        ),
    ) -> Applied {
        let starter = acting.caller;
        let caller = starter.account();
        if base_index != self.state.last_index {
            return Applied::conflict(index, "conflict: retry");
        }
        if outcome.status == Status::Ok {
            let c = &self.state.component;
            let deltas = (!outcome.joins.is_empty())
                .then(|| diff_deltas(|key| tx.get_hidden(rows::CKV, key), &outcome.diff));
            let starts = outcome.compute_starts.iter().flat_map(|s| &s.inputs);
            let mut used: Vec<&str> = starts.map(|i| i.id.as_str()).collect();
            used.extend(
                outcome
                    .xcalls
                    .iter()
                    .flat_map(|x| &x.refs)
                    .map(String::as_str),
            );
            for change in &outcome.job_changes {
                if let jobs::JobChange::Submit { submission: s, .. } = change {
                    used.extend(s.inputs.iter().chain([&s.yaml]).map(String::as_str));
                }
            }
            let mut claimed = BTreeSet::new();
            let refused = outcome.joins.iter().find_map(|j| {
                let mark = outcome.files.iter().find(|f| f.id == j.id);
                let Some(m) = mark else {
                    return Some("conflict: a join without its file");
                };
                if !j.parts.iter().all(|p| claimed.insert(p.as_str())) {
                    return Some("conflict: a part is in two joins");
                }
                if (j.parts.iter()).any(|p| *p != j.id && used.contains(&p.as_str())) {
                    return Some("conflict: a join part is an input of this call");
                }
                let deltas = deltas.as_ref()?;
                c.blobs.join_refusal(m, &j.parts, deltas)
            });
            if let Some(why) = refused {
                return Applied::conflict(index, why);
            }
        }
        let on_disk = self.records_on_disk().is_some();
        let c = &mut self.state.component;
        c.head.last_ts_ms = c.head.last_ts_ms.max(ts_ms);
        if outcome.status == Status::Ok {
            // Files first, so the references this entry's diff stores to them are counted.
            let mut known = BTreeSet::new();
            for mark in &outcome.files {
                match outcome.joins.iter().find(|j| j.id == mark.id) {
                    Some(j) => {
                        let sources = c.blobs.join_sources(&j.parts, taint);
                        if parse_hex32(&j.id).is_some_and(|id| c.blobs.records.contains_key(&id)) {
                            let _new = known.insert(&j.id);
                        }
                        c.blobs.add_file(tx, mark, ts_ms, &sources);
                    }
                    None => c.blobs.add_file(tx, mark, ts_ms, taint),
                }
            }
            if let Some(held) = body {
                let by = Some(held.uploader.clone());
                c.blobs.add_uploaded(tx, &held.mark, ts_ms, by);
            }
            for held in received {
                let by = held.uploader.clone();
                c.blobs
                    .add_received(tx, &held.mark, ts_ms, by, &held.sources);
            }
            if !outcome.diff.is_empty() {
                // References to blobs move with the values that hold them.
                let mut deltas = BTreeMap::new();
                for w in &outcome.diff {
                    let new = w.value.as_ref().map(|v| v.0.as_slice());
                    let prev = tx.replace_hidden(rows::CKV, &w.key.0, new);
                    ref_deltas(&mut deltas, prev.as_deref(), new);
                    if on_disk {
                        continue;
                    }
                    // Copies only the paths a run's view still shares.
                    let _prev = match new {
                        Some(v) => c.kv.insert(w.key.0.clone(), v.to_vec()),
                        None => c.kv.remove(&w.key.0),
                    };
                }
                deltas.retain(|_, d| *d != 0);
                c.blobs.count(tx, &deltas, ts_ms);
                if self.changes_tx.receiver_count() > 0 {
                    // Sent with the entry's other changes once it applied (`AppMachine::apply`).
                    self.changed_keys
                        .extend(outcome.diff.iter().map(|w| w.key.0.clone()));
                }
            }
            let c = &mut self.state.component;
            for j in &outcome.joins {
                for (id, charged) in c.blobs.consume_parts(tx, &j.id, &j.parts) {
                    if known.contains(&j.id) {
                        c.queue_collect(hex::encode(id), charged);
                    }
                }
            }
            self.apply_run_changes(tx, ts_ms, starter, outcome);
            self.apply_job_changes(tx, ts_ms, acting, &outcome.job_changes);
            if !outcome.xcalls.is_empty() {
                let c = &mut self.state.component;
                c.head.xcall.send(
                    tx,
                    &c.tables,
                    &outcome.xcalls,
                    outcome.keep_queue,
                    (ts_ms, &self.app_id),
                    &mut c.blobs,
                );
            }
            if !outcome.actions.is_empty() {
                let c = &mut self.state.component;
                let refused = c
                    .head
                    .actions
                    .start(&c.tables, &outcome.actions, starter, ts_ms);
                for a in refused {
                    self.action_failed(
                        tx,
                        index,
                        starter,
                        &a.id,
                        &a.method,
                        "too many pending actions",
                    );
                }
            }
            for (seq, e) in outcome.events.iter().enumerate() {
                self.push_event(
                    tx,
                    EventRecord {
                        index,
                        seq: u32::try_from(seq).unwrap_or(u32::MAX),
                        kind: e.kind.clone(),
                        data: e.data.clone(),
                        audience: Some(e.audience.clone()),
                        caller: caller.map(str::to_owned),
                        visitor: e.visitor.clone(),
                    },
                );
            }
        }
        Applied {
            index,
            status: outcome.status.clone(),
            result: outcome.result.clone(),
            error: outcome.error.clone(),
            events: if outcome.status == Status::Ok {
                outcome.events.clone()
            } else {
                Vec::new()
            },
            conflict: false,
            timeout: false,
        }
    }

    /// Remember a call's answer under its idempotency key until its class's retention
    /// (24 hours for a caller's key, 10 minutes for a `node:` key) is past its entry's
    /// timestamp ([Idempotency](https://calimero-network.github.io/core/protocol/write-path/#idempotency)).
    fn remember_component(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        caller: &Caller,
        key: &str,
        (applied, body_hash, call_hash): (&Applied, Option<String>, Option<String>),
        (opened, logged, page_key, judged, ring_events): (
            Option<&[String]>,
            bool,
            bool,
            bool,
            bool,
        ),
    ) {
        let id = idem_key(caller, key);
        // The class (and so the TTL) is the call's key's prefix.
        let class = idempotency::class_of(key, page_key);
        let mut applied = applied.clone();
        // A `node:` key serves quick retries, the node's own or an SDK's (`node:c-…`), so its record
        // points at the ring's events; a retry after the ring dropped them answers without them.
        let ring = (ring_events && class == 1)
            .then(|| self.ring_span(applied.events.len()))
            .flatten()
            .map(|(first, count)| RingSpan { first, count });
        if ring.is_some() {
            applied.events = Vec::new();
        }
        let record = IdemRecord {
            applied,
            expires_ms: ts_ms.saturating_add(idempotency::ttl_ms(class)),
            body_hash,
            call_hash,
            opened: opened.map(<[String]>::to_vec),
            logged,
            judged,
            ring,
        };
        match crate::stored::row(&record) {
            Ok(v) => idempotency::record(
                tx,
                &IDEM_ROWS,
                &mut self.state.component.head.idempotency,
                class,
                &id,
                &v,
            ),
            Err(e) => tx.fail(e),
        }
    }

    /// Forget the records past their class's retention, judged against the earlier of the
    /// newest applied entry's timestamp and this entry's own (`idempotency::expiry_now`).
    fn expire_component(&mut self, tx: &mut StateTx<'_>, entry_ts_ms: Option<u64>) {
        let now = idempotency::expiry_now(self.state.component.head.last_ts_ms, entry_ts_ms);
        idempotency::expire(
            tx,
            &IDEM_ROWS,
            &mut self.state.component.head.idempotency,
            self.idem_limits,
            now,
            stamps,
        );
    }

    /// The ring position of the oldest event a live `node:` receipt points at (`u64::MAX` for
    /// none; 0, so nothing is dropped, while there are more receipts to look at than one entry
    /// may, by count or by a step of bytes: an old one holds a copy of its events). Receipts
    /// found to hold nothing are not looked at again.
    pub(crate) fn oldest_held_event(&mut self, tx: &StateTx<'_>, now_ms: u64) -> u64 {
        let receipts = self.state.component.head.idempotency[1];
        let oldest = self.state.events_first;
        let Some(ring) = &mut self.state.ring_bytes else {
            return u64::MAX;
        };
        ring.receipts_from = ring.receipts_from.max(receipts.first);
        let mut read = 0;
        for _ in 0..self.idem_limits.step {
            if ring.receipts_from >= receipts.next {
                return u64::MAX;
            }
            if read >= ring.step() {
                return 0;
            }
            let raw = tx
                .get(&rows::corder(1, ring.receipts_from))
                .and_then(|key| tx.get_hidden(rows::CIDEM, &key));
            read += raw.as_ref().map_or(0, |raw| raw.len() as u64);
            let held = raw
                .and_then(|raw| decode_in::<IdemRecord>(tx, rows::CIDEM, &raw))
                .filter(|r| r.expires_ms > now_ms)
                .and_then(|r| r.ring)
                .filter(|span| span.first + u64::from(span.count) > oldest);
            if let Some(span) = held {
                return span.first;
            }
            ring.receipts_from += 1;
        }
        0
    }

    /// A call the head's job delivery method does not pair with its delivery: refused, and a
    /// delivery to a release marking no method ends; one marking another is retried with it.
    fn unpaired_call(&mut self, index: u64, call: &CallEntry) -> Applied {
        match &call.delivery {
            Some(_) if self.state.component.head.job_delivery.is_some() => {
                Applied::conflict(index, "conflict: the job delivery method moved")
            }
            Some(from) if !self.is_delivery(from, call) => {
                Applied::conflict(index, "conflict: not the delivery")
            }
            Some(from) => {
                let code = Some(job_deliveries::NO_DELIVERY_METHOD);
                let _ended = self.end_delivery(from, code, call.ts_ms);
                host_answer(index, false, "WrongKind")
            }
            None => host_answer(index, false, "WrongKind"),
        }
    }

    fn note_id(&mut self, term: u64, seq: u64) {
        let head = &mut self.state.component.head;
        head.last_id = head.last_id.max((term, seq));
    }

    /// A tick for a slot at or before the timer's last applied one changes
    /// nothing (two leaders around a failover proposed it); any other is applied
    /// like a call and its slot recorded, whatever its status.
    fn apply_tick(&mut self, tx: &mut StateTx<'_>, index: u64, tick: &TickEntry) -> Applied {
        if self.tick_applied(&tick.timer, tick.scheduled_ms) {
            return Applied::conflict(index, "slot already applied");
        }
        let a = self.apply_component_outcome(
            tx,
            index,
            tick.base_index,
            tick.ts_ms,
            &tick.outcome,
            (jobs::Acting::SYSTEM, None, &[], &[]),
        );
        if !a.conflict {
            self.state
                .component
                .head
                .usage
                .note(tick.ts_ms, &tick.outcome.usage);
            let _prev = self
                .state
                .component
                .head
                .timers
                .insert(tick.timer.clone(), tick.scheduled_ms);
            #[cfg(feature = "testing")]
            {
                self.ticks.push_back(TickApplied {
                    timer: tick.timer.clone(),
                    scheduled_ms: tick.scheduled_ms,
                    applied: a.clone(),
                });
                if self.ticks.len() > TICK_RING {
                    let _old = self.ticks.pop_front();
                }
            }
        }
        a
    }

    /// Records a node command's answer under its request's key, as a call's is; the first
    /// answer under a key stays.
    fn remember_command(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        key: Option<&str>,
        applied: &Applied,
    ) {
        let known = key.is_some_and(|k| replay_in(tx, &Caller::System, k).is_some());
        if let (Some(key), false) = (key, known) {
            self.remember_component(
                tx,
                ts_ms,
                &Caller::System,
                key,
                (applied, None, None),
                (None, false, false, false, false),
            );
        }
    }

    /// `componentEgressed` or, with `exported`, `componentExported`: one row of the egress log
    /// or the export log, as long as it names distinct files.
    fn apply_stream_log(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        exported: bool,
        (counted, whole): (u64, bool),
        (refs, by, bytes, ts_ms): (Vec<String>, String, u64, u64),
    ) -> Applied {
        let c = &mut self.state.component;
        c.head.last_ts_ms = c.head.last_ts_ms.max(ts_ms);
        let fits = stream_row_fits(&refs, &by);
        if fits {
            let ref_count = counted.max(refs.len() as u64);
            let row = blobs::EgressRow {
                seq: 0,
                refs: refs.into_iter().take(blobs::MAX_EGRESS_ROW_REFS).collect(),
                ref_count,
                whole,
                by,
                bytes,
                at_ms: ts_ms,
                count: 1,
            };
            if exported {
                c.blobs.log_export(tx, row);
            } else {
                c.blobs.log_egress(tx, row);
            }
        }
        let what = if exported { "export" } else { "egress" };
        host_answer(index, fits, &format!("not an {what} of files"))
    }

    /// Apply one entry of a component app. An entry that is not a component's
    /// (an SDK 0.12 app's format) changes nothing.
    pub(crate) fn apply_component(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        command: &[u8],
    ) -> Vec<u8> {
        // An entry a later release wrote in a newer format is not applied in part: it answers
        // as a malformed one does (the same on every replica of this release), and says why.
        match entry_format(command) {
            Some(ENTRY_FORMAT) => {}
            format => {
                // Applied as a no-op, it would leave this replica on a state the
                // replicas that read it no longer have: the group stops instead.
                let n = crate::metrics::undecodable_entry(crate::metrics::LogKind::App);
                tracing::error!(
                    index,
                    ?format,
                    undecodable = n,
                    "an entry in a format this release does not read: the group stops here; run a release that reads it"
                );
                tx.fail(format_args!(
                    "app entry {index} is in format {format:?}, which this release does not read"
                ));
                let detail = match format {
                    None => "entry format marker is not a number".to_owned(),
                    Some(f) if f > ENTRY_FORMAT => format!(
                        "entry format {f}, which a later release wrote; this release reads \
                         entry format {ENTRY_FORMAT}"
                    ),
                    Some(f) => format!(
                        "entry format {f}, from an earlier release's hard cutover; this \
                         release reads entry format {ENTRY_FORMAT}"
                    ),
                };
                return crate::app::applied_bytes(
                    index,
                    &Applied {
                        index,
                        status: Status::Trap,
                        result: Value::Null,
                        error: json!({ "kind": "Fault", "detail": detail }),
                        events: Vec::new(),
                        conflict: true,
                        timeout: false,
                    },
                );
            }
        }
        // The state this entry applies on, before it writes anything.
        let digest_before = tx.digest();
        let cmd = decode_entry(command);
        let entry_ts_ms = match &cmd {
            Ok(ComponentCmd::Init { ts_ms, .. }) => Some(*ts_ms),
            Ok(ComponentCmd::Call(call)) => Some(call.ts_ms),
            Ok(ComponentCmd::Tick(tick)) => Some(tick.ts_ms),
            Ok(ComponentCmd::ComputeFinal(done)) => Some(done.ts_ms),
            Ok(
                ComponentCmd::File { ts_ms, .. }
                | ComponentCmd::BytesEgress { ts_ms, .. }
                | ComponentCmd::Egressed { ts_ms, .. }
                | ComponentCmd::Exported { ts_ms, .. }
                | ComponentCmd::Sweep { ts_ms }
                | ComponentCmd::XcallDone { ts_ms, .. }
                | ComponentCmd::JobDeliveryDone { ts_ms, .. }
                | ComponentCmd::JobCancel { ts_ms, .. }
                | ComponentCmd::JobsTransferred { ts_ms, .. }
                | ComponentCmd::ActionEnd { ts_ms, .. }
                | ComponentCmd::UnloggedRun { ts_ms, .. },
            ) => Some(*ts_ms),
            Ok(
                ComponentCmd::Upgrade { .. }
                | ComponentCmd::SecretSet { .. }
                | ComponentCmd::SecretClear { .. }
                | ComponentCmd::BlobsCollected { .. }
                | ComponentCmd::ComputeAttempt(_)
                | ComponentCmd::Barrier
                | ComponentCmd::Restored { .. },
            )
            | Err(_) => None,
        };
        let added_from = self.state.events_next;
        let event_budget = match &cmd {
            Ok(ComponentCmd::Call(call)) => call.event_budget,
            Ok(ComponentCmd::Tick(tick)) => tick.event_budget,
            _ => None,
        };
        match &cmd {
            Ok(ComponentCmd::Init {
                id_term, id_seq, ..
            }) => self.note_id(*id_term, *id_seq),
            Ok(ComponentCmd::Call(call)) => self.note_id(call.id_term, call.id_seq),
            Ok(ComponentCmd::Tick(tick)) => self.note_id(tick.id_term, tick.id_seq),
            // A job run's final runs no app code, so app code's ids never count it.
            Ok(ComponentCmd::ComputeFinal(done))
                if self.run_record(&done.run).is_none_or(|r| r.job.is_none()) =>
            {
                self.note_id(done.id_term, done.id_seq);
            }
            _ => {}
        }
        let applied = match cmd {
            Ok(ComponentCmd::Init {
                bundle,
                compute_bundle,
                job_delivery,
                base_index,
                ts_ms,
                outcome,
                ..
            }) => {
                // Init applies once: it succeeded (`initialized`) or failed for good
                // (`init_error`). An upgrade taken before it gives the app a bundle,
                // not an init.
                if self.state.initialized || self.state.init_error.is_some() {
                    Applied::conflict(index, "already initialized")
                } else {
                    // The runs init starts name its bundle and compute component.
                    let before = self.state.bundle.replace(bundle.clone());
                    let before_compute = std::mem::replace(
                        &mut self.state.component.head.compute_bundle,
                        compute_bundle.clone(),
                    );
                    let a = self.apply_component_outcome(
                        tx,
                        index,
                        base_index,
                        ts_ms,
                        &outcome,
                        (jobs::Acting::SYSTEM, None, &[], &[]),
                    );
                    if a.conflict {
                        self.state.bundle = before;
                        self.state.component.head.compute_bundle = before_compute;
                    } else {
                        self.state.component.head.usage.note(ts_ms, &outcome.usage);
                        self.state.executor = Some(crate::types::Executor::Component);
                        self.state.bundle = Some(bundle);
                        self.state.component.head.job_delivery = job_delivery;
                        self.state.component.head.install_ts_ms = ts_ms;
                        self.state.initialized = outcome.status == Status::Ok;
                        if !self.state.initialized {
                            self.state.init_error = Some(json!({
                                "status": outcome.status,
                                "error": outcome.error,
                            }));
                        }
                    }
                    a
                }
            }
            Ok(ComponentCmd::Upgrade {
                bundle,
                compute_bundle,
                job_delivery,
                base_index,
                restore_point,
                ts_ms,
            }) => {
                let a = self.apply_component_outcome(
                    tx,
                    index,
                    base_index,
                    0,
                    &Outcome::default(),
                    (jobs::Acting::SYSTEM, None, &[], &[]),
                );
                if !a.conflict {
                    // Taken before `init` applied: the entry names the executor.
                    self.state.executor = Some(crate::types::Executor::Component);
                    let left = self.state.bundle.replace(bundle);
                    let head = &mut self.state.component.head;
                    let left_compute = std::mem::replace(&mut head.compute_bundle, compute_bundle);
                    head.job_delivery = job_delivery;
                    head.switched =
                        left.zip(restore_point)
                            .map(|(bundle, restore_point)| Switched {
                                bundle,
                                compute_bundle: left_compute,
                                restore_point,
                                ts_ms,
                            });
                }
                a
            }
            Ok(ComponentCmd::Call(call)) => {
                let built_elsewhere = call
                    .base_digest
                    .as_ref()
                    .is_some_and(|d| *d != hex::encode(digest_before));
                // Followers hold no ABI, so the head's method is what keeps a delivery and its method paired.
                let delivery_mismatch = call.delivery.is_some()
                    != (self.state.component.head.job_delivery.as_ref() == Some(&call.method));
                let delivery = call.delivery.as_ref().filter(|_| !delivery_mismatch);
                let a = if built_elsewhere {
                    Applied::conflict(index, "conflict: retry")
                } else if delivery_mismatch {
                    self.unpaired_call(index, &call)
                } else if delivery.is_some_and(|from| !self.is_delivery(from, &call)) {
                    Applied::conflict(index, "conflict: not the delivery")
                } else {
                    self.apply_component_outcome(
                        tx,
                        index,
                        call.base_index,
                        call.ts_ms,
                        &call.outcome,
                        (
                            jobs::Acting {
                                caller: &call.caller,
                                via: call.via.as_deref(),
                                // An xcall, delivered (`xcall`) or synchronous (`via`, or an
                                // app caller), never funds a job from a recorded budget.
                                max_usage: call
                                    .max_usage
                                    .filter(|_| call.xcall.is_none() && call.via.is_none()),
                                result_method: false,
                                drawn: Some((call.id_term, call.id_seq)),
                            },
                            call.body.as_ref(),
                            &call.received,
                            &[],
                        ),
                    )
                };
                if !a.conflict {
                    self.state
                        .component
                        .head
                        .usage
                        .note(call.ts_ms, &call.outcome.usage);
                }
                let wrote = !call.outcome.diff.is_empty() || !call.outcome.files.is_empty();
                if !a.conflict && a.status == Status::Ok && wrote {
                    self.state.component.head.note_write(call.ts_ms);
                }
                if let (Some(key), false) = (&call.idempotency_key, a.conflict) {
                    let spent = (
                        &a,
                        call.body_hash.clone(),
                        Some(call_hash(&call.method, &call.args)),
                    );
                    let opened = (
                        call.opened.as_deref(),
                        call.egressed.is_some(),
                        call.page_key,
                        call.judged,
                        call.ring_events,
                    );
                    self.remember_component(tx, call.ts_ms, &call.caller, key, spent, opened);
                }
                if let (Some(e), false) = (&call.egressed, a.conflict) {
                    let by = crate::api::named(&call.caller);
                    let row = (e.refs.clone(), by, e.bytes, call.ts_ms);
                    let logged = self.apply_stream_log(tx, index, false, (e.ref_count, false), row);
                    debug_assert!(logged.status == Status::Ok, "the leader checked the row");
                }
                // Whatever its status, a delivered xcall was answered: an app error or a trap
                // is a final answer, never retried.
                if let (Some(from), false) = (&call.xcall, a.conflict) {
                    self.state.component.head.xcall.delivered(from);
                }
                if let (Some(from), false) = (delivery, a.conflict) {
                    let refused = (a.status != Status::Ok).then_some(job_deliveries::APP_REFUSED);
                    let _pending = self.end_delivery(from, refused, call.ts_ms);
                }
                a
            }
            Ok(ComponentCmd::Tick(tick)) => self.apply_tick(tx, index, &tick),
            Ok(ComponentCmd::File {
                mark,
                ts_ms,
                key,
                uploader,
            }) => {
                let c = &mut self.state.component;
                c.head.last_ts_ms = c.head.last_ts_ms.max(ts_ms);
                let a = if parse_hex32(&mark.id).is_some() {
                    c.blobs.add_uploaded(tx, &mark, ts_ms, uploader);
                    c.head.note_write(ts_ms);
                    Applied {
                        result: json!({ "mark": mark }),
                        ..host_answer(index, true, "")
                    }
                } else {
                    host_answer(index, false, "file exists")
                };
                self.remember_command(tx, ts_ms, key.as_deref(), &a);
                a
            }
            Ok(ComponentCmd::BytesEgress {
                on,
                by,
                epoch,
                ts_ms,
            }) => {
                let c = &mut self.state.component;
                c.head.last_ts_ms = c.head.last_ts_ms.max(ts_ms);
                c.blobs.set_egress(
                    tx,
                    blobs::EgressSwitch {
                        on,
                        by,
                        at_ms: ts_ms,
                        epoch,
                    },
                );
                host_answer(index, true, "")
            }
            Ok(ComponentCmd::Egressed {
                refs,
                by,
                bytes,
                ts_ms,
            }) => self.apply_stream_log(tx, index, false, (0, false), (refs, by, bytes, ts_ms)),
            Ok(ComponentCmd::Exported {
                refs,
                ref_count,
                whole,
                by,
                bytes,
                ts_ms,
            }) => self.apply_stream_log(
                tx,
                index,
                true,
                (ref_count, whole),
                (refs, by, bytes, ts_ms),
            ),
            Ok(ComponentCmd::Barrier) => host_answer(index, true, ""),
            Ok(ComponentCmd::Restored { .. }) => {
                let head = &mut self.state.component.head;
                head.id_term_base = head.id_term_base.max(head.last_id.0);
                host_answer(index, true, "")
            }
            Ok(ComponentCmd::ComputeAttempt(attempt)) => {
                self.apply_compute_attempt(index, &attempt)
            }
            Ok(ComponentCmd::ComputeFinal(done)) => self.apply_compute_final(tx, index, &done),
            Ok(ComponentCmd::SecretSet { name, secret }) => {
                let mut all = instance_secrets_in(tx);
                if all.len() >= calimero_bundle::MAX_SECRETS && !all.contains_key(&name) {
                    host_answer(index, false, "too many secrets")
                } else {
                    let _prev = all.insert(name, secret);
                    put_instance_secrets(tx, &all);
                    host_answer(index, true, "")
                }
            }
            Ok(ComponentCmd::SecretClear { name }) => {
                let mut all = instance_secrets_in(tx);
                let had = all.remove(&name).is_some();
                put_instance_secrets(tx, &all);
                host_answer(index, had, "no value of that secret here")
            }
            Ok(ComponentCmd::ActionEnd {
                id,
                failed,
                retry,
                ts_ms,
                attempt,
                usage,
            }) => {
                let c = &mut self.state.component;
                c.head.last_ts_ms = c.head.last_ts_ms.max(ts_ms);
                // Each attempt ends once, so its usage counts once, whichever leaders ran it.
                let ended = match c.tables.actions().get(&id) {
                    None => Err("no such pending action"),
                    Some(record) if attempt.is_some_and(|a| a != record.attempts) => {
                        Err("that attempt ended already")
                    }
                    Some(record) if retry => {
                        let c = &mut self.state.component;
                        c.head.actions.retried(&c.tables, record);
                        Ok(())
                    }
                    Some(record) => {
                        let c = &mut self.state.component;
                        let _was = c.head.actions.ended(&c.tables, &id);
                        if let Some(why) = &failed {
                            self.action_failed(tx, index, &record.caller, &id, &record.method, why);
                        }
                        Ok(())
                    }
                };
                match ended {
                    Ok(()) => {
                        if let Some(usage) = &usage {
                            self.state.component.head.usage.note(ts_ms, usage);
                        }
                        host_answer(index, true, "")
                    }
                    Err(why) => host_answer(index, false, why),
                }
            }
            Ok(ComponentCmd::UnloggedRun { ts_ms, usage }) => {
                let head = &mut self.state.component.head;
                head.last_ts_ms = head.last_ts_ms.max(ts_ms);
                head.usage.note(ts_ms, &usage);
                host_answer(index, true, "")
            }
            Ok(ComponentCmd::JobCancel { job, ts_ms }) => {
                let head = &mut self.state.component.head;
                head.last_ts_ms = head.last_ts_ms.max(ts_ms);
                let refused = self.cancel_running(&job, ts_ms).err();
                host_answer(index, refused.is_none(), refused.unwrap_or_default())
            }
            Ok(ComponentCmd::JobsTransferred { owner, ts_ms }) => {
                let head = &mut self.state.component.head;
                head.last_ts_ms = head.last_ts_ms.max(ts_ms);
                self.end_jobs_of_other_owners(&owner, ts_ms);
                host_answer(index, true, "")
            }
            Ok(ComponentCmd::JobDeliveryDone {
                job,
                index: delivery,
                code,
                ts_ms,
            }) => {
                let from = job_deliveries::DeliveryFrom {
                    job,
                    index: delivery,
                };
                let done = self.apply_delivery_done(&from, &code, ts_ms);
                host_answer(
                    index,
                    done,
                    "not a pending delivery, or not a delivery's code",
                )
            }
            Ok(ComponentCmd::XcallDone { seq, dead, ts_ms }) => {
                let c = &mut self.state.component;
                let head = c.tables.outbox().get(&seq);
                c.head.last_ts_ms = c.head.last_ts_ms.max(ts_ms);
                let done = c
                    .head
                    .xcall
                    .done(&c.tables, head, seq, dead.as_deref(), ts_ms);
                host_answer(index, done, "not the outbox's head")
            }
            Ok(ComponentCmd::Sweep { ts_ms }) => {
                let head = &mut self.state.component.head;
                head.last_ts_ms = head.last_ts_ms.max(ts_ms);
                head.last_sweep_ms = head.last_sweep_ms.max(ts_ms);
                self.expire_jobs(ts_ms);
                self.release_jobs(tx, ts_ms);
                host_answer(index, true, "")
            }
            Ok(ComponentCmd::BlobsCollected { ids }) => {
                let head = &mut self.state.component.head;
                head.collect.retain(|id| !ids.contains(id));
                let freed: u64 = ids
                    .iter()
                    .filter_map(|id| head.collect_files.remove(id))
                    .sum();
                Applied {
                    result: json!({ "freed": freed }),
                    ..host_answer(index, true, "")
                }
            }
            Err(e) => {
                // As in the system log (`system::cluster_version`): a feature gate keeps
                // every entry within what each replica applies, so one this replica cannot
                // decode was written by a later release. Skipped, it would leave this replica
                // on a state the others no longer have: the group stops on it instead.
                // The log names the error, never its words: a decoder's words can quote the
                // entry (a call's arguments), and this line, and the group's stop reason built
                // from `fail`, reach the operator.
                let n = crate::metrics::undecodable_entry(crate::metrics::LogKind::App);
                let named = crate::log_safe::cbor(&e);
                error!(index, error_kind = %named, undecodable = n,
                    "an app entry this node cannot decode: the group stops here; run a release that reads it");
                tx.fail(format_args!("app entry {index} does not decode: {named}"));
                return crate::app::applied_bytes(
                    index,
                    &Applied {
                        index,
                        status: Status::Trap,
                        result: Value::Null,
                        error: json!({ "kind": "Fault", "detail": format!("not a component's entry: {e}") }),
                        events: Vec::new(),
                        conflict: true,
                        timeout: false,
                    },
                );
            }
        };
        self.expire_component(tx, entry_ts_ms);
        if let Some(budget) = event_budget.filter(|_| !applied.conflict) {
            self.set_event_budget(budget);
        }
        if let Some(now) =
            idempotency::expiry_now(self.state.component.head.last_ts_ms, entry_ts_ms)
        {
            self.state.component.expire_blobs(tx, now);
            // Last, so the entry's own receipt holds its events.
            self.trim_events(tx, now, added_from);
        }
        crate::app::applied_bytes(index, &applied)
    }
}

// Apply reads host rows through the batch's `StateTx`, never the group's committed
// state: a replica catching up (a new replica of a moved app, a restarted one) applies
// many entries in one batch, and an entry must see the rows the entries before it in
// the batch wrote, as its leader, which applied them one at a time, did. The readers on
// `AppMachine` (`outgoing`, `action_record`, `component_replay`) are for the node's
// routes and its leader's polls, between batches.

/// A row read inside an apply, decoded. A row that does not decode fails the batch
/// (`StateTx::fail`) and reads as absent: the replica stops on this entry rather than
/// apply it as if the row were not there, which the other replicas would not do.
fn decode_in<T: serde::de::DeserializeOwned>(
    tx: &StateTx<'_>,
    family: u8,
    raw: &[u8],
) -> Option<T> {
    match crate::stored::read(raw) {
        Ok(v) => Some(v),
        Err(e) => {
            tx.fail(format_args!(
                "a row of family {family} does not decode: {}",
                crate::log_safe::cbor(&e)
            ));
            None
        }
    }
}

/// The answer remembered for `caller`'s key `key` as `tx` leaves it.
fn replay_in(tx: &StateTx<'_>, caller: &Caller, key: &str) -> Option<Applied> {
    let raw = tx.get_hidden(rows::CIDEM, idem_key(caller, key).as_bytes())?;
    decode_in::<IdemRecord>(tx, rows::CIDEM, &raw).map(|r| r.applied)
}

/// A blob id as the host commands carry it (hex).
pub(crate) fn parse_hex32(id: &str) -> Option<[u8; 32]> {
    let raw = <[u8; 32]>::try_from(hex::decode(id).ok()?).ok()?;
    (hex::encode(raw) == id).then_some(raw)
}

/// The values of the secrets a run's release binds, ahead of the operator's: for each name
/// the release declares, the instance's own value, else the one its deployment's managers
/// set (`SystemState::deployment_secrets_of`). A name the release does not declare gets
/// neither; the outbound gate attaches each only where its binding says.
#[must_use]
pub fn run_secrets(
    own: &InstanceSecrets,
    deployment: Option<&InstanceSecrets>,
    declared: &BTreeMap<String, calimero_bundle::BundleSecret>,
) -> calimero_outbound::OwnSecrets {
    let values = run_secret_values(own, deployment, declared)
        .into_iter()
        .map(|(name, value)| (name, zeroize::Zeroizing::new(value.0.clone())))
        .collect();
    calimero_outbound::OwnSecrets(values)
}

const SECRETS_ROW: &[u8] = b"all";

fn instance_secrets_in(tx: &StateTx<'_>) -> InstanceSecrets {
    tx.get_hidden(rows::CSECRET, SECRETS_ROW)
        .and_then(|raw| decode_in(tx, rows::CSECRET, &raw))
        .unwrap_or_default()
}

fn put_instance_secrets(tx: &mut StateTx<'_>, all: &InstanceSecrets) {
    if all.is_empty() {
        tx.delete_hidden(rows::CSECRET, SECRETS_ROW);
        return;
    }
    match crate::stored::row(all) {
        Ok(v) => tx.put_hidden(rows::CSECRET, SECRETS_ROW, &v),
        Err(e) => tx.fail(e),
    }
}

/// Whether `row` holds an instance's own secrets.
pub(crate) fn is_secrets_row(row: &calimero_log::PortableRow) -> bool {
    matches!(row, calimero_log::PortableRow::Hidden { tag, .. } if *tag == rows::CSECRET)
}

/// Whether the row a group stores under `key` holds an instance's own secrets.
pub(crate) fn is_secrets_key(key: &[u8]) -> bool {
    key.first() == Some(&rows::CSECRET)
}

/// The state row that holds `all`; none without a secret.
pub(crate) fn secrets_row(
    all: &InstanceSecrets,
) -> eyre::Result<Option<calimero_log::PortableRow>> {
    if all.is_empty() {
        return Ok(None);
    }
    Ok(Some(calimero_log::PortableRow::Hidden {
        tag: rows::CSECRET,
        key: SECRETS_ROW.to_vec(),
        value: crate::stored::row(all)?,
    }))
}

impl AppMachine {
    /// The instance's own secrets (`rows::CSECRET`), as applied here.
    #[must_use]
    pub fn instance_secrets(&self) -> InstanceSecrets {
        self.try_instance_secrets().unwrap_or_default()
    }

    /// [`Self::instance_secrets`], or why they do not read.
    pub(crate) fn try_instance_secrets(&self) -> eyre::Result<InstanceSecrets> {
        let Some(g) = self.state.kv.group() else {
            eyre::bail!("the app has no state here");
        };
        let raw = g.try_get_hidden(rows::CSECRET, SECRETS_ROW)?;
        raw.map_or_else(
            || Ok(InstanceSecrets::new()),
            |r| Ok(crate::stored::read(&r)?),
        )
    }
}

/// The answer to a host command (an upload, a delete, a collection): `Ok`, or an
/// `AppError` with `why`.
pub(crate) fn host_answer(index: u64, ok: bool, why: &str) -> Applied {
    Applied {
        index,
        status: if ok { Status::Ok } else { Status::AppError },
        result: Value::Null,
        error: if ok {
            Value::Null
        } else {
            Value::String(why.to_owned())
        },
        events: Vec::new(),
        conflict: false,
        timeout: false,
    }
}

/// The ticks a replica applied, newest last (feature `testing`).
#[cfg(feature = "testing")]
pub type Ticks = std::collections::VecDeque<TickApplied>;

/// What the host core asks the node about identity, answered from this node's
/// replica of the system state at the moment it asks (the run is the leader's,
/// and only its outcome is logged).
pub struct SysDirectory {
    node: Weak<Node>,
    app_id: AppId,
}

impl SysDirectory {
    #[must_use]
    pub fn new(node: Weak<Node>, app_id: AppId) -> Self {
        Self { node, app_id }
    }

    fn with<R: Default>(
        &self,
        f: impl FnOnce(&crate::system::SystemState, &crate::types::AppRecord) -> R,
    ) -> R {
        let Some(node) = self.node.upgrade() else {
            return R::default();
        };
        node.sys(|s| {
            s.apps
                .records
                .get(&self.app_id)
                .map(|a| f(s, a))
                .unwrap_or_default()
        })
    }

    /// The app's organization, read from the shard that owns it (its tenant
    /// group once the control plane is sharded), not from this (root) state: the
    /// app record and its id are root's, but its members and teams live in the
    /// tenant group, so the caller-standing host functions below must read them
    /// there (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    fn with_org<R: Default>(&self, f: impl FnOnce(&crate::types::Org) -> R) -> R {
        let Some(node) = self.node.upgrade() else {
            return R::default();
        };
        let Some(org_id) = node.sys(|s| s.apps.records.get(&self.app_id).map(|a| a.org.clone()))
        else {
            return R::default();
        };
        node.org_of(&org_id).as_ref().map(f).unwrap_or_default()
    }
}

fn host_role(r: crate::types::OrgRole) -> host::OrgRole {
    match r {
        crate::types::OrgRole::Guest => host::OrgRole::Guest,
        crate::types::OrgRole::Member => host::OrgRole::Member,
        crate::types::OrgRole::Admin => host::OrgRole::Admin,
        crate::types::OrgRole::Owner => host::OrgRole::Owner,
    }
}

impl host::Directory for SysDirectory {
    fn org(&self) -> Option<String> {
        self.with(|_, a| Some(a.org.clone()))
    }

    fn app_owner(&self) -> String {
        self.with(|_, a| a.owner.clone())
    }

    fn org_role(&self, account: &str) -> Option<host::OrgRole> {
        self.with_org(|o| o.role(account).map(host_role))
    }

    fn in_team(&self, account: &str, team: &str) -> bool {
        self.with_org(|o| o.in_team(account, team))
    }

    fn team_exists(&self, team: &str) -> bool {
        self.with_org(|o| o.teams.contains_key(team))
    }

    /// The app's own organization only: for `account`, at most the
    /// app's org with the account's role in it. A component runs code the platform
    /// doesn't vet, so it never maps its callers' memberships in other tenants.
    fn orgs_of(&self, account: &str) -> Vec<(String, host::OrgRole)> {
        let org_id = self.with(|_, a| a.org.clone());
        self.with_org(|o| {
            o.role(account)
                .map(|r| vec![(org_id.clone(), host_role(r))])
                .unwrap_or_default()
        })
    }

    fn job_module(
        &self,
        submitter: Option<&str>,
        package: &str,
        version: &str,
    ) -> Result<host::JobModule, &'static str> {
        let orgs = (self.node.upgrade())
            .map(|node| node.release_org_view(package))
            .unwrap_or_default();
        let pin = self.with(|s, a| jobs::pin_for(s, a, submitter, &orgs, package, version));
        match pin {
            None => Err(host::MODULE_UNAVAILABLE),
            Some(p) if p.refused => Err(host::MODULE_NOT_ALLOWED),
            Some(p) => Ok(host::JobModule {
                package: p.package,
                version: p.version,
                compute: p.compute,
                by_org: p.by_org,
                methods: (p.methods.into_iter())
                    .map(|(name, c)| {
                        let caps = host::ComputeCaps {
                            fuel: c.fuel,
                            memory_mib: c.memory_mib,
                            wall_secs: c.wall_secs,
                            result: String::new(),
                        };
                        (name, caps)
                    })
                    .collect(),
            }),
        }
    }

    /// A unit member the instance was created with, else an app its owner attached.
    fn linked(&self, name: &str) -> Option<String> {
        self.with(|_, a| a.links.get(name).or_else(|| a.attached.get(name)).cloned())
    }

    /// The instance whose unit this app is a member of: the app whose `links` (the apps its
    /// release created with it) hold this one, as the system state stands. An attached app
    /// is no member; an instance deleted since names none.
    fn unit_of(&self) -> Option<String> {
        self.with(|s, a| s.unit_parent(&a.app_id).map(str::to_owned))
    }

    /// The scope of `account`'s grant ([`crate::system::SystemState::grant_scope`]), as JSON
    /// text, as the system state stands.
    fn grant_scope(&self, account: &str) -> Option<String> {
        self.with(|s, a| s.grant_scope(a, account))
            .map(|v| v.to_string())
    }
}

/// The ABI JSON a component embeds (its top-level `calimero:abi` section), as the
/// build wrote it; `None` when it carries none.
#[must_use]
pub fn embedded_abi(component: &[u8]) -> Option<Value> {
    for payload in wasmparser::Parser::new(0).parse_all(component) {
        match payload {
            Ok(wasmparser::Payload::CustomSection(section)) if section.name() == "calimero:abi" => {
                return serde_json::from_slice(section.data()).ok();
            }
            // A nested module's or component's sections are not the component's own.
            Ok(
                wasmparser::Payload::ModuleSection { .. }
                | wasmparser::Payload::ComponentSection { .. },
            ) => {}
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

/// What a replica answers `internal/xcalls`: messages waiting, and those never delivered.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicaXcalls {
    pending: u64,
    #[serde(default)]
    dead_first: u64,
    dead_letters: Vec<xcall::DeadLetter>,
}

/// `GET /apps/{app}/xcalls`: messages waiting, and a page of those never delivered, oldest first.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XcallsReport {
    pending: u64,
    items: Vec<xcall::DeadLetter>,
    next: Option<String>,
}

impl ReplicaXcalls {
    /// The page of dead letters after the cursor key `after`.
    pub fn page(self, after: Option<&str>, limit: usize) -> XcallsReport {
        let numbered = (self.dead_first..).zip(self.dead_letters);
        let (page, next) =
            crate::report::page_of(numbered, after, limit, |(n, _)| format!("{n:020}"));
        XcallsReport {
            pending: self.pending,
            items: page.into_iter().map(|(_, d)| d).collect(),
            next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::SEGMENT_BYTES;
    use calimero_collections::encoding::key::KeyPart;

    /// Each credential spends its own keys: a person's session, each API key of the account,
    /// each visitor of each link and the anonymous caller never share a record.
    #[test]
    fn each_credential_has_its_own_idempotency_keys() {
        let callers = [
            Caller::Account {
                account: "a".into(),
            },
            Caller::ApiKey {
                key: "1".into(),
                account: "a".into(),
            },
            Caller::ApiKey {
                key: "2".into(),
                account: "a".into(),
            },
            Caller::Visitor {
                link: "l".into(),
                key: "v".into(),
            },
            Caller::Visitor {
                link: "l".into(),
                key: "w".into(),
            },
            Caller::Visitor {
                link: "m".into(),
                key: "v".into(),
            },
            Caller::Public,
            Caller::System,
            Caller::App { app: "a".into() },
        ];
        let keys: std::collections::BTreeSet<_> =
            callers.iter().map(|c| idem_key(c, "k")).collect();
        assert_eq!(keys.len(), callers.len(), "{keys:?}");
    }

    /// A key's record names its call: another method or other arguments hash apart.
    #[test]
    fn a_call_hash_names_the_method_and_arguments() {
        let set = call_hash("set", &serde_json::json!({ "key": "b", "value": "x" }));
        assert_eq!(
            set,
            call_hash("set", &serde_json::json!({ "key": "b", "value": "x" }))
        );
        assert_ne!(
            set,
            call_hash("set", &serde_json::json!({ "key": "b", "value": "y" }))
        );
        assert_ne!(
            set,
            call_hash("put", &serde_json::json!({ "key": "b", "value": "x" }))
        );
        assert_ne!(
            call_hash("a", &Value::Null),
            call_hash("a", &serde_json::json!(""))
        );
    }

    /// A command as its log entry, as a `Result` for the tests' `.unwrap()`s.
    fn enc(cmd: &ComponentCmd) -> Result<Vec<u8>, std::convert::Infallible> {
        Ok(encode_entry(cmd))
    }

    /// Any value as an entry of this release's format: an entry no command encodes to (a
    /// field missing, another type), as another writer or an earlier shape would log it.
    fn raw_entry<T: Serialize>(v: &T) -> Vec<u8> {
        let mut out = vec![ENTRY_FORMAT as u8];
        out.extend_from_slice(&crate::stored::entry(v).unwrap());
        out
    }

    /// An entry as a JSON value, to change it.
    fn entry_value(entry: &[u8]) -> Value {
        crate::stored::read(&entry[1..]).unwrap()
    }

    mod builds;
    mod disk_records;
    mod job_deliveries;
    mod job_receipts;
    mod job_ticks;
    mod jobs;
    mod replays;
    mod runs;
    mod xcall_refs;
    use crate::component::blobs::BLOB_IDLE_MS;

    /// The test harness, which has no log, refuses a run whose entry would be over the
    /// log's cap by measuring it with `calimero_app_host::entry_bytes`. That must be the
    /// length of the entry this node writes for the same run, for every status and every
    /// part a harness run can produce (keys and values in base64, events with each audience,
    /// xcalls, actions, outbound records, usage), for calls and ticks.
    #[test]
    fn the_host_cores_entry_size_is_the_logs() {
        use calimero_app_host::{EntryIds, EntryOf};
        let exchange = |ok: bool| {
            let request = host::HttpRequest {
                method: "POST".into(),
                url: "https://api.example.com/x?y=1".into(),
                headers: vec![("a".into(), "b".into())],
                body: vec![7; 300],
            };
            let response = if ok {
                Ok(host::HttpResponse {
                    status: 201,
                    headers: vec![("c".into(), "d\"e".into())],
                    body: b"{\"ok\":true}".to_vec(),
                })
            } else {
                Err("refused".to_owned())
            };
            host::HttpExchange::record(&request, &response)
        };
        let ok = host::Outcome {
            stream: Vec::new(),
            status: host::Status::Ok,
            result: br#"{"id":"7","n":[1,2.5,"\u00e9"]}"#.to_vec(),
            diff: vec![
                host::Write {
                    key: vec![0, 0, 0, 0, 0, 0, 0, 1, 0x30, b'k', 0, 0],
                    value: Some(vec![0xA1, 0x61, b'a', 0x18, 200]),
                },
                host::Write {
                    key: vec![0, 0, 0, 0, 0, 0, 0, 1, 0x30, b'g', 0, 0],
                    value: None,
                },
            ],
            events: [
                host::Audience::All,
                host::Audience::Caller,
                host::Audience::Accounts(vec!["acct-1".into(), "acct-2".into()]),
                host::Audience::Team("t".into()),
                host::Audience::OrgMembers("o".into()),
                host::Audience::OrgAdmins("o".into()),
            ]
            .into_iter()
            .map(|audience| host::Event {
                name: "Moved".into(),
                data: br#"{"to":"x","by":"\"q\""}"#.to_vec(),
                audience,
            })
            .collect(),
            xcalls: vec![
                host::Xcall {
                    refs: Vec::new(),
                    app: "other".into(),
                    method: "take".into(),
                    args: br#"{"n":"1"}"#.to_vec(),
                },
                host::Xcall {
                    refs: Vec::new(),
                    app: "other".into(),
                    method: "ping".into(),
                    args: Vec::new(),
                },
            ],
            actions: vec![host::ActionStart {
                id: "a.1.2.0".into(),
                method: "fetch".into(),
                args: br#"{"u":"v"}"#.to_vec(),
            }],
            logs: Vec::new(),
            http: vec![exchange(true), exchange(false)],
            new_files: Vec::new(),
            joined: Vec::new(),
            compute_starts: Vec::new(),
            compute_cancels: Vec::new(),
            job_changes: Vec::new(),
            usage: host::Usage {
                fuel: 123_456,
                cpu: std::time::Duration::from_millis(17),
                writes: 2,
                peak_memory: 0,
            },
            read_set: None,
        };
        let failed = |status| host::Outcome {
            status,
            http: vec![exchange(true)],
            ..ok.clone()
        };
        let outcomes = [
            ok.clone(),
            failed(host::Status::AppError {
                code: "Taken".into(),
                message: r#"{"start":"7"}"#.into(),
            }),
            failed(host::Status::AppError {
                code: "Odd".into(),
                message: "not json".into(),
            }),
            failed(host::Status::Trap {
                kind: host::TrapKind::HostDenied,
                detail: "entry too large".into(),
            }),
        ];
        let callers = [
            (
                host::Caller::Account("acct-1".into()),
                Caller::Account {
                    account: "acct-1".into(),
                },
            ),
            (
                host::Caller::ApiKey {
                    key_id: "k1".into(),
                    account: "acct-1".into(),
                },
                Caller::ApiKey {
                    key: "k1".into(),
                    account: "acct-1".into(),
                },
            ),
            (host::Caller::System, Caller::System),
            (
                host::Caller::App("other".into()),
                Caller::App {
                    app: "other".into(),
                },
            ),
            (
                host::Caller::Visitor {
                    link: "l".into(),
                    key: "ab".into(),
                },
                Caller::Visitor {
                    link: "l".into(),
                    key: "ab".into(),
                },
            ),
        ];
        let ids = EntryIds {
            ts_ms: 1_700_000_000_123,
            base_index: 41,
            id_term: 3,
            id_seq: 9,
        };
        let args = br#"{"title":"hi","n":"18446744073709551615"}"#;
        for out in &outcomes {
            for (host_caller, caller) in &callers {
                let cmd = ComponentCmd::Call(Box::new(CallEntry {
                    base_digest: None,
                    body: None,
                    received: Vec::new(),
                    body_hash: None,
                    egressed: None,
                    opened: None,
                    page_key: false,
                    ring_events: false,
                    event_budget: None,
                    judged: false,
                    via: None,
                    max_usage: None,
                    method: "addNote".into(),
                    args: serde_json::from_slice(args).expect("json"),
                    caller: caller.clone(),
                    idempotency_key: None,
                    consent: None,
                    ts_ms: ids.ts_ms,
                    base_index: ids.base_index,
                    id_term: ids.id_term,
                    id_seq: ids.id_seq,
                    outcome: Outcome::from_host(out.clone()),
                    xcall: None,
                    delivery: None,
                }));
                let of = EntryOf::Call {
                    method: "addNote",
                    args,
                    caller: host_caller,
                };
                assert_eq!(
                    calimero_app_host::entry_bytes(of, ids, out),
                    encode_entry(&cmd).len(),
                    "{:?} by {caller:?}",
                    out.status
                );
            }
            let bundle = "ab".repeat(32);
            let cmd = ComponentCmd::Init {
                bundle: bundle.clone(),
                compute_bundle: None,
                job_delivery: None,
                base_index: ids.base_index,
                ts_ms: ids.ts_ms,
                id_term: ids.id_term,
                id_seq: ids.id_seq,
                outcome: Box::new(Outcome::from_host(out.clone())),
            };
            assert_eq!(
                calimero_app_host::entry_bytes(EntryOf::Init { bundle: &bundle }, ids, out),
                encode_entry(&cmd).len()
            );
            for previous_ms in [None, Some(1_000)] {
                let cmd = ComponentCmd::Tick(Box::new(TickEntry {
                    timer: "sweep".into(),
                    scheduled_ms: 2_000,
                    previous_ms,
                    ts_ms: ids.ts_ms,
                    base_index: ids.base_index,
                    id_term: ids.id_term,
                    id_seq: ids.id_seq,
                    outcome: Outcome::from_host(out.clone()),
                    event_budget: None,
                }));
                let of = EntryOf::Tick {
                    timer: "sweep",
                    scheduled_ms: 2_000,
                    previous_ms,
                };
                assert_eq!(
                    calimero_app_host::entry_bytes(of, ids, out),
                    encode_entry(&cmd).len()
                );
            }
        }
    }

    /// A run's secrets: the instance's own value first, then its deployment's, each only
    /// for a name the release declares; none for a name it does not.
    #[test]
    fn a_runs_secrets_are_the_instances_then_its_deployments() {
        let secret = |v: &str| InstanceSecret {
            value: SecretValue(v.into()),
            fingerprint: SecretValue(v.into()).fingerprint(),
            set_by: "account:a".into(),
            set_at: 1,
        };
        let declared: BTreeMap<String, calimero_bundle::BundleSecret> = ["A", "B", "C"]
            .into_iter()
            .map(|n| {
                (
                    n.to_owned(),
                    calimero_bundle::BundleSecret::header(
                        "api.example.com",
                        &["/"],
                        &format!("x-{}", n.to_ascii_lowercase()),
                        None,
                    ),
                )
            })
            .collect();
        let own =
            InstanceSecrets::from([("A".into(), secret("own-a")), ("X".into(), secret("own-x"))]);
        let deployment = InstanceSecrets::from([
            ("A".into(), secret("dep-a")),
            ("B".into(), secret("dep-b")),
            ("Y".into(), secret("dep-y")),
        ]);
        let got = |own: &InstanceSecrets, d: Option<&InstanceSecrets>| -> Vec<(String, String)> {
            run_secrets(own, d, &declared)
                .0
                .into_iter()
                .map(|(k, v)| (k, v.to_string()))
                .collect()
        };
        assert_eq!(
            got(&own, Some(&deployment)),
            [("A".into(), "own-a".into()), ("B".into(), "dep-b".into())]
        );
        assert_eq!(
            got(&InstanceSecrets::new(), Some(&deployment)),
            [("A".into(), "dep-a".into()), ("B".into(), "dep-b".into())]
        );
        assert_eq!(got(&own, None), [("A".into(), "own-a".into())]);
        assert!(got(&InstanceSecrets::new(), None).is_empty());
        // Its `Debug` names them, never a value.
        let printed = format!("{:?}", run_secrets(&own, Some(&deployment), &declared));
        assert!(
            !printed.contains("own-a") && !printed.contains("dep-b"),
            "{printed}"
        );
    }

    #[test]
    fn a_mark_listing_uppercase_hex_is_not_well_formed() {
        let mut mark = FileMark::fixture(0xab, 10);
        assert!(mark.segment_hashes().is_some());
        mark.segments[0] = mark.segments[0].to_uppercase();
        assert!(mark.segment_hashes().is_none());
    }

    /// A logged run's outbound exchange is part of the outcome its entry carries,
    /// whatever the status, and reads back from the entry's bytes as it was recorded.
    #[test]
    fn a_runs_outbound_exchange_is_recorded_in_its_entry() {
        let request = host::HttpRequest {
            method: "POST".into(),
            url: "https://challenges.cloudflare.com/turnstile/v0/siteverify".into(),
            headers: vec![("Content-Type".into(), "x".into())],
            body: b"response=t".to_vec(),
        };
        let response = Ok(host::HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: br#"{"success":true}"#.to_vec(),
        });
        let out = Outcome::from_host(host::Outcome {
            stream: Vec::new(),
            status: host::Status::AppError {
                code: "No".into(),
                message: "{}".into(),
            },
            result: Vec::new(),
            diff: Vec::new(),
            events: Vec::new(),
            xcalls: Vec::new(),
            actions: Vec::new(),
            logs: Vec::new(),
            http: vec![host::HttpExchange::record(&request, &response)],
            new_files: Vec::new(),
            joined: Vec::new(),
            compute_starts: Vec::new(),
            compute_cancels: Vec::new(),
            job_changes: Vec::new(),
            usage: host::Usage::default(),
            read_set: None,
        });
        let entry: Outcome = serde_json::from_slice(&serde_json::to_vec(&out).unwrap()).unwrap();
        assert_eq!(entry.http.len(), 1);
        let x = &entry.http[0];
        assert_eq!(x.status, Some(200));
        assert_eq!(x.response_body.0, br#"{"success":true}"#);
        // The request as the app made it: never the secret the node attached.
        assert_eq!(x.body.0, b"response=t");
        // An outcome without one keeps its old bytes (no `http` key).
        let plain = serde_json::to_value(Outcome::default()).unwrap();
        assert!(plain.get("http").is_none());
    }

    #[test]
    fn the_outcome_of_a_run_carries_its_new_files_as_marks_and_only_when_ok() {
        let run = |status| host::Outcome {
            stream: Vec::new(),
            status,
            result: Vec::new(),
            diff: Vec::new(),
            events: Vec::new(),
            xcalls: Vec::new(),
            actions: Vec::new(),
            logs: Vec::new(),
            http: Vec::new(),
            compute_starts: Vec::new(),
            compute_cancels: Vec::new(),
            job_changes: Vec::new(),
            new_files: vec![host::NewFile {
                content_type: None,
                id: fid(1),
                size: 5,
                sha256: vec![1; 32],
                segments: vec![calimero_app_host::NewSegment {
                    hash: [1; 32],
                    bytes: vec![3; 21],
                }],
            }],
            joined: Vec::new(),
            usage: host::Usage::default(),
            read_set: None,
        };
        let ok = Outcome::from_host(run(host::Status::Ok));
        assert_eq!(ok.files, [mark(1)]);
        // The segments' bytes are not in what the log carries.
        assert!(!serde_json::to_string(&ok).unwrap().contains("\"bytes\""));
        let trapped = Outcome::from_host(run(host::Status::Trap {
            kind: host::TrapKind::Fault,
            detail: String::new(),
        }));
        assert!(trapped.files.is_empty());
    }

    /// App logs (`env::log`, stdout, stderr) can hold user data, so neither a call's nor a
    /// timer's entry keeps them, whatever the status; an entry an earlier release logged with
    /// `logs` still decodes and applies.
    #[test]
    fn a_runs_log_lines_never_reach_its_entry() {
        const LINE: &str = "user typed: my secret diagnosis";
        let run = |status| host::Outcome {
            stream: Vec::new(),
            status,
            result: b"null".to_vec(),
            diff: Vec::new(),
            events: Vec::new(),
            xcalls: Vec::new(),
            actions: Vec::new(),
            logs: vec![LINE.to_owned()],
            http: Vec::new(),
            new_files: Vec::new(),
            joined: Vec::new(),
            compute_starts: Vec::new(),
            compute_cancels: Vec::new(),
            job_changes: Vec::new(),
            usage: host::Usage::default(),
            read_set: None,
        };
        let statuses = [
            host::Status::Ok,
            host::Status::AppError {
                code: "No".into(),
                message: "{}".into(),
            },
            host::Status::Trap {
                kind: host::TrapKind::Fault,
                detail: String::new(),
            },
        ];
        for status in statuses {
            let outcome = Outcome::from_host(run(status));
            let call = enc(&ComponentCmd::Call(Box::new(CallEntry {
                base_digest: None,
                body: None,
                received: Vec::new(),
                body_hash: None,
                egressed: None,
                opened: None,
                page_key: false,
                ring_events: false,
                event_budget: None,
                judged: false,
                via: None,
                max_usage: None,
                method: "m".into(),
                args: Value::Null,
                caller: Caller::Account {
                    account: "a".into(),
                },
                idempotency_key: None,
                consent: None,
                ts_ms: 1,
                base_index: 1,
                id_term: 1,
                id_seq: 1,
                outcome: outcome.clone(),
                xcall: None,
                delivery: None,
            })))
            .unwrap();
            let timer = enc(&ComponentCmd::Tick(Box::new(TickEntry {
                timer: "beat".into(),
                scheduled_ms: 1,
                previous_ms: None,
                ts_ms: 1,
                base_index: 1,
                id_term: 1,
                id_seq: 1,
                outcome,
                event_budget: None,
            })))
            .unwrap();
            for bytes in [call, timer] {
                let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
                assert!(!has(LINE.as_bytes()), "{bytes:02x?}");
                assert!(!has(b"logs"), "{bytes:02x?}");
            }
        }
        // An entry that carries a `logs` field (as entries once did) reads, the field ignored.
        let old = raw_entry(
            &json!({"op":"componentCall", "args": { "method":"m","args":null,
            "caller":{"kind":"account","account":"a"},"tsMs":1,"baseIndex":1,"idTerm":1,"idSeq":1,
            "outcome":{"status":"ok","result":null,"error":null,"diff":[],"events":[],
            "logs":["user typed: my secret diagnosis"]} }}),
        );
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        assert!(!r.apply(2, &old).conflict);
    }

    #[test]
    fn only_wall_clock_and_node_unavailability_are_retryable() {
        use host::TrapKind::*;
        let wire: Vec<_> = [
            OutOfFuel,
            Timeout,
            Cancelled,
            Unavailable,
            OutOfMemory,
            StackOverflow,
            Fault,
            HostDenied,
        ]
        .into_iter()
        .map(|kind| (trap_name(kind), Outcome::trap(kind, "d").is_retryable()))
        .collect();
        assert_eq!(
            wire,
            [
                ("OutOfFuel", false),
                ("Timeout", true),
                ("Cancelled", false),
                ("Unavailable", true),
                ("OutOfMemory", false),
                ("StackOverflow", false),
                ("Fault", false),
                ("HostDenied", false),
            ]
        );
        assert!(!Outcome::default().is_retryable());
    }

    /// A row an apply read but could not decode read as absent, and
    /// the batch went on (a replayed
    /// call ran again, an idempotency record was dropped). It now fails the batch.
    #[test]
    fn a_row_an_apply_cannot_decode_fails_the_batch() {
        let rig = Rig::new();
        let state = rig.engine.group_state(5);
        let mut tx = StateTx::new(&state);
        let run_key = tables::record_key("runs", &[KeyPart::Str("run-1".into())]);
        tx.put_hidden(rows::TABLES, &run_key, b"not cbor");
        tx.put_hidden(rows::CIDEM, b"system|k", b"not json");
        tx.commit().unwrap();

        let opened = tables::AppTables::open(state.clone()).unwrap();
        assert!(opened.runs().get("run-1").is_none());
        let mut tx = StateTx::new(&state);
        opened.flush(&mut tx);
        assert!(
            tx.failed(),
            "an undecodable run record reads as an unknown run"
        );

        let tx = StateTx::new(&state);
        let caller = Caller::System;
        let _absent = replay_in(&tx, &caller, "k");
        assert!(
            tx.failed(),
            "an undecodable idempotency record reads as no record"
        );

        let opened = tables::AppTables::open(state.clone()).unwrap();
        assert!(opened.runs().get("run-2").is_none());
        let mut tx = StateTx::new(&state);
        opened.flush(&mut tx);
        assert!(!tx.failed(), "an absent row is no fault");
    }

    /// The same for retention: an idempotency record this replica cannot decode is not
    /// dropped as expired (the others still answer from theirs); the batch fails.
    #[test]
    fn an_undecodable_idempotency_record_is_never_expired() {
        let rig = Rig::new();
        let state = rig.engine.group_state(5);
        let mut rings = [idempotency::Ring::default(); 2];
        let mut tx = StateTx::new(&state);
        idempotency::record(&mut tx, &IDEM_ROWS, &mut rings, 0, "acct|k", b"not json");
        tx.commit().unwrap();

        let mut tx = StateTx::new(&state);
        let limits = idempotency::Limits {
            keep: [0, 0],
            ..idempotency::Limits::default()
        };
        idempotency::expire(
            &mut tx,
            &IDEM_ROWS,
            &mut rings,
            limits,
            Some(u64::MAX),
            stamps,
        );
        assert!(tx.failed(), "the record was dropped as expired");
        assert_eq!(rings[0].first, 0, "the ring moved past the record");
    }

    /// A machine on a real, empty group state (the log's store, in a temp dir).
    struct Rig {
        _dir: tempfile::TempDir,
        engine: Arc<calimero_log::Engine>,
        machine: AppMachine,
        /// Its entries, replayed once the test is done with it.
        log: replays::Log,
    }

    struct NoTransport;
    impl calimero_log::Transport for NoTransport {
        fn send(
            &self,
            _target: calimero_log::NodeId,
            _addr: String,
            _group: calimero_log::GroupId,
            _request: calimero_log::RpcRequest,
        ) -> calimero_log::BoxFuture<Result<calimero_log::RpcResponse, String>> {
            Box::pin(async { Err("no peers".to_owned()) })
        }
    }

    impl Rig {
        fn new() -> Self {
            Self::keeping(records::as_tested())
        }

        /// A rig whose store keeps the rows under `ordered_tags` in the order of their keys.
        fn keeping(ordered_tags: &'static [u8]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let engine = calimero_log::Engine::open(
                1,
                dir.path(),
                &[7; 32],
                Arc::new(NoTransport),
                calimero_log::Config {
                    ordered_tags,
                    ..calimero_log::Config::default()
                },
            )
            .unwrap();
            let mut machine = AppMachine::new("app".into());
            calimero_log::Machine::attach(&mut machine, engine.group_state(5));
            Self {
                _dir: dir,
                engine,
                machine,
                log: replays::Log::default(),
            }
        }

        /// Applies `cmd` as entry `index`, its batch written unsynced (the temp dir goes with
        /// the test): a test of a thousand entries waited on the disk once per entry.
        fn apply(&mut self, index: u64, cmd: &[u8]) -> Applied {
            let state = self.machine.state.kv.group().unwrap().clone();
            self.log.before(&self.machine, &state);
            let mut tx = StateTx::new(&state);
            let out = calimero_log::Machine::apply(&mut self.machine, index, cmd, &mut tx);
            self.log.push(index, cmd, tx.digest());
            tx.commit_unsynced().unwrap();
            calimero_log::Machine::committed(&mut self.machine);
            self.log.after(&self.machine);
            serde_json::from_slice(&out).unwrap()
        }

        /// Applies `cmd` and answers whether its batch failed to commit, which stops
        /// a running group's Raft core on that entry.
        fn apply_stops(&mut self, index: u64, cmd: &[u8]) -> bool {
            let state = self.engine.group_state(5);
            self.log.before(&self.machine, &state);
            let mut tx = StateTx::new(&state);
            let _out = calimero_log::Machine::apply(&mut self.machine, index, cmd, &mut tx);
            let moved = tx.digest();
            let stops = tx.commit_unsynced().is_err();
            if !stops {
                self.log.push(index, cmd, moved);
                calimero_log::Machine::committed(&mut self.machine);
                self.log.after(&self.machine);
            }
            stops
        }

        /// Applies `cmds`, the first at index `first`, as one batch, the way a replica
        /// catching up from the log does: one `StateTx`, committed after the last entry.
        fn apply_batch(&mut self, first: u64, cmds: &[Vec<u8>]) -> Vec<Applied> {
            let state = self.engine.group_state(5);
            self.log.before(&self.machine, &state);
            let mut tx = StateTx::new(&state);
            let mut before = tx.digest();
            let out = cmds
                .iter()
                .zip(first..)
                .map(|(cmd, index)| {
                    let out = calimero_log::Machine::apply(&mut self.machine, index, cmd, &mut tx);
                    self.log.push_after(index, cmd, before, tx.digest());
                    before = tx.digest();
                    serde_json::from_slice(&out).unwrap()
                })
                .collect();
            tx.commit_unsynced().unwrap();
            calimero_log::Machine::committed(&mut self.machine);
            self.log.after(&self.machine);
            out
        }
    }

    fn init(base: u64) -> Vec<u8> {
        enc(&ComponentCmd::Init {
            bundle: "b".into(),
            compute_bundle: None,
            job_delivery: None,
            base_index: base,
            ts_ms: 1,
            id_term: 1,
            id_seq: 1,
            outcome: Box::default(),
        })
        .unwrap()
    }

    fn call(index_base: u64, key: Option<&str>, diff: Vec<Write>) -> Vec<u8> {
        enc(&ComponentCmd::Call(Box::new(CallEntry {
            base_digest: None,
            body: None,
            received: Vec::new(),
            body_hash: None,
            egressed: None,
            opened: None,
            page_key: false,
            ring_events: false,
            event_budget: None,
            judged: false,
            via: None,
            max_usage: None,
            method: "m".into(),
            args: Value::Null,
            caller: Caller::Account {
                account: "a".into(),
            },
            idempotency_key: key.map(str::to_owned),
            consent: None,
            ts_ms: 1,
            base_index: index_base,
            id_term: 1,
            id_seq: 1,
            outcome: Outcome {
                diff,
                ..Outcome::default()
            },
            xcall: None,
            delivery: None,
        })))
        .unwrap()
    }

    fn tick(base: u64, slot: u64, status: Status, diff: Vec<Write>) -> Vec<u8> {
        enc(&ComponentCmd::Tick(Box::new(TickEntry {
            timer: "beat".into(),
            scheduled_ms: slot,
            previous_ms: None,
            ts_ms: slot,
            base_index: base,
            id_term: 1,
            id_seq: slot,
            outcome: Outcome {
                status,
                diff,
                ..Outcome::default()
            },
            event_budget: None,
        })))
        .unwrap()
    }

    fn w(k: &str, v: &str) -> Write {
        Write {
            key: Bytes(k.as_bytes().to_vec()),
            value: Some(Bytes(v.as_bytes().to_vec())),
        }
    }

    /// The id of a file in these tests: hex of 32 bytes, all `n`.
    fn fid(n: u8) -> String {
        hex::encode(FileMark::fixture_id(n))
    }

    fn mark(n: u8) -> FileMark {
        FileMark {
            sha256: Bytes(vec![1; 32]),
            ..FileMark::fixture(n, 5)
        }
    }

    /// A stored value that is a `BlobRef` to the blob with id `id`.
    fn blob_ref(id: [u8; 32]) -> Vec<u8> {
        calimero_cbor::to_vec(&calimero_cbor::Value::Tag(
            calimero_app_host::BLOB_REF_TAG,
            Box::new(calimero_cbor::Value::Bytes(id.to_vec())),
        ))
        .unwrap()
    }

    /// A write of a `BlobRef` to file `n`.
    fn store_ref(key: &str, n: u8) -> Write {
        store_blob(key, FileMark::fixture_id(n))
    }

    fn store_blob(key: &str, id: [u8; 32]) -> Write {
        Write {
            key: Bytes(key.as_bytes().to_vec()),
            value: Some(Bytes(blob_ref(id))),
        }
    }

    fn remove(key: &str) -> Write {
        Write {
            key: Bytes(key.as_bytes().to_vec()),
            value: None,
        }
    }

    fn file_call(
        base: u64,
        ts_ms: u64,
        status: Status,
        files: Vec<FileMark>,
        diff: Vec<Write>,
    ) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(&call(base, None, diff)).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.ts_ms = ts_ms;
            c.outcome.status = status;
            c.outcome.files = files;
        }
        encode_entry(&cmd)
    }

    /// The hex of file `n`'s only segment.
    fn seg(n: u8) -> String {
        hex::encode([n; 32])
    }

    /// `ids` in the order `held` and `queued` answer.
    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    fn held(r: &Rig) -> Vec<String> {
        let records = &r.machine.state.component.blobs.records;
        sorted(records.keys().map(hex::encode).collect())
    }

    fn queued(r: &Rig) -> Vec<String> {
        sorted(r.machine.state.component.head.collect.clone())
    }

    /// A `page:` key is classed past its prefix only on an entry the leader marked, so every
    /// node gives an unmarked one the expiry it always had, whatever it runs.
    #[test]
    fn a_page_key_is_classed_past_its_prefix_only_on_a_marked_entry() {
        let who = Caller::Account {
            account: "a".into(),
        };
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let (unmarked, marked) = ("page:node:u", "page:node:m");
        let _u = r.apply(2, &call(1, Some(unmarked), vec![]));
        let mut entry = entry_value(&call(2, Some(marked), vec![]));
        entry["args"]["pageKey"] = json!(true);
        let _m = r.apply(3, &raw_entry(&entry));
        let expires = |key: &str| r.machine.component_expiry(&who, key).expect("a record");
        assert_eq!(expires(unmarked), 1 + idempotency::ttl_ms(0));
        assert_eq!(expires(marked), 1 + idempotency::ttl_ms(1));
    }

    /// A `page:` key finds its caller's unjudged record under the bare key, as a call sent
    /// before the class applied wrote it, and no other caller's, nor a judged one.
    #[test]
    fn a_page_key_finds_its_callers_record_under_the_bare_key() {
        let mine = Caller::Account {
            account: "a".into(),
        };
        let other = Caller::Account {
            account: "b".into(),
        };
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let judged = CallEntry {
            judged: true,
            ..call_entry("j", None, false)
        };
        let _j = r.apply(2, &enc(&ComponentCmd::Call(Box::new(judged))).unwrap());
        let _k = r.apply(3, &call(2, Some("k"), vec![]));
        let found = |who: &Caller, key: &str| r.machine.component_record(who, key).is_some();
        assert!(found(&mine, "page:k"));
        assert!(!found(&other, "page:k"));
        assert!(!found(&mine, "page:other"));
        assert!(found(&mine, "j"));
        assert!(!found(&mine, "page:j"), "a judged record is its own key's");
    }

    /// A call entry with the fields of the egress row and the retention class.
    fn call_entry(key: &str, egressed: Option<Egressed>, page_key: bool) -> CallEntry {
        let ComponentCmd::Call(mut entry) =
            serde_json::from_value(entry_value(&call(1, Some(key), vec![]))).unwrap()
        else {
            unreachable!()
        };
        entry.opened = egressed.as_ref().map(|e| e.refs.clone());
        entry.egressed = egressed;
        entry.page_key = page_key;
        *entry
    }

    /// Replicas applying the same entry keep the same expiry and the same egress row: both
    /// come from the entry alone, never from the node's own cluster version.
    #[test]
    fn replicas_applying_an_entry_keep_its_expiry_and_row() {
        let who = Caller::Account {
            account: "a".into(),
        };
        let row = Egressed {
            refs: vec!["ab".repeat(32)],
            ref_count: 1,
            bytes: 5,
        };
        let entries = [
            init(0),
            enc(&ComponentCmd::Call(Box::new(CallEntry {
                judged: true,
                ..call_entry("page:node:k", Some(row), true)
            })))
            .unwrap(),
        ];
        let [mut leader, mut follower] = [Rig::new(), Rig::new()];
        for rig in [&mut leader, &mut follower] {
            for (i, e) in entries.iter().enumerate() {
                let _a = rig.apply(i as u64 + 1, e);
            }
        }
        let seen = |r: &Rig| {
            (
                r.machine.component_expiry(&who, "page:node:k"),
                r.machine.state.component.blobs.egress_log.rows.clone(),
                r.machine
                    .component_record(&who, "page:node:k")
                    .map(|s| (s.opened, s.logged, s.judged)),
            )
        };
        let got = seen(&leader);
        assert_eq!(got, seen(&follower));
        assert!(
            got.0.is_some() && got.1.len() == 1 && got.2.is_some(),
            "{got:?}"
        );
    }

    /// An entry and an idempotency record whose new fields are unset encode to the bytes the
    /// previous release's definitions give, so a node of it reads and replays them alike.
    #[test]
    fn unset_new_fields_leave_the_previous_releases_bytes() {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct PrevCall {
            method: String,
            args: Value,
            caller: Caller,
            idempotency_key: Option<String>,
            consent: Option<Value>,
            ts_ms: u64,
            base_index: u64,
            id_term: u64,
            id_seq: u64,
            outcome: Outcome,
            #[serde(skip_serializing_if = "Option::is_none")]
            xcall: Option<XcallFrom>,
            #[serde(skip_serializing_if = "Option::is_none")]
            base_digest: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            body: Option<CallBody>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            received: Vec<CallBody>,
            #[serde(skip_serializing_if = "Option::is_none")]
            body_hash: Option<String>,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct PrevRecord {
            applied: Applied,
            expires_ms: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            body_hash: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            call_hash: Option<String>,
        }
        let e = call_entry("k", None, false);
        let prev = PrevCall {
            method: e.method.clone(),
            args: e.args.clone(),
            caller: e.caller.clone(),
            idempotency_key: e.idempotency_key.clone(),
            consent: e.consent.clone(),
            ts_ms: e.ts_ms,
            base_index: e.base_index,
            id_term: e.id_term,
            id_seq: e.id_seq,
            outcome: e.outcome.clone(),
            xcall: None,
            base_digest: None,
            body: None,
            received: Vec::new(),
            body_hash: None,
        };
        assert_eq!(
            crate::stored::entry(&e).unwrap(),
            crate::stored::entry(&prev).unwrap()
        );
        let applied = Applied::unlogged(3, Outcome::default());
        let record = IdemRecord {
            applied: applied.clone(),
            expires_ms: 9,
            body_hash: None,
            call_hash: Some("h".into()),
            opened: None,
            logged: false,
            judged: false,
            ring: None,
        };
        let prev = PrevRecord {
            applied,
            expires_ms: 9,
            body_hash: None,
            call_hash: Some("h".into()),
        };
        assert_eq!(
            crate::stored::row(&record).unwrap(),
            crate::stored::row(&prev).unwrap()
        );
    }

    /// This release writes and applies the current format only. A release candidate's entries
    /// (JSON; CBOR with fields beside `op`; marker 3), the previous format's (an entry of the
    /// removed pipeline engine among them), such a body behind this release's marker, one a later
    /// release marks newer, and one whose first byte is no marker each stop the group, so a replica
    /// never applies part of one; the next entry of this release's format then applies.
    #[test]
    fn an_entry_of_another_format_stops_the_group() {
        assert_eq!(entry_format(&init(0)), Some(ENTRY_FORMAT));
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let current = file_call(1, 1, Status::Ok, vec![mark(1)], vec![]);
        let json = br#"{"op":"componentBarrier"}"#;
        // A release candidate's CBOR: the command's fields beside `op`.
        let calimero_cbor::Value::Map(tagged) =
            calimero_cbor::from_slice::<calimero_cbor::Value>(&current[1..]).unwrap()
        else {
            panic!("an entry is a map");
        };
        let mut fields = Vec::new();
        for (k, v) in tagged {
            match (k.as_text(), v) {
                (Some("args"), calimero_cbor::Value::Map(args)) => fields.extend(args),
                (_, v) => fields.push((k, v)),
            }
        }
        let flat = calimero_cbor::to_vec_in_order(&calimero_cbor::Value::Map(fields)).unwrap();
        // What 1.0.0 logged, the pipeline engine's entries among them: a well-formed body behind marker 1.
        let previous = [&[1_u8][..], &current[1..]].concat();
        // The same flat body behind this release's marker: it does not decode, so it stops too.
        let mismarked = [&[ENTRY_FORMAT as u8][..], &flat].concat();
        let rc_3 = [&[3_u8][..], &current[1..]].concat();
        let newer = [&[ENTRY_FORMAT as u8 + 1][..], &current[1..]].concat();
        let garbled = [&[0xff][..], &current[1..]].concat();
        for (entry, format) in [
            (&json[..], None),
            (&previous, Some(1)),
            (&rc_3, Some(3)),
            (&mismarked, Some(ENTRY_FORMAT)),
            (&newer, Some(ENTRY_FORMAT + 1)),
            (&garbled, None),
        ] {
            assert_eq!(entry_format(entry), format);
            assert!(
                r.apply_stops(2, entry),
                "applied as a no-op, the replica would go on without what the others applied"
            );
            assert!(held(&r).is_empty(), "nothing of it applied");
            assert_eq!(r.machine.state.last_index, 1, "the group stopped before it");
        }
        assert!(!r.apply(2, &current).conflict);
        assert_eq!(held(&r), [fid(1)]);
    }

    /// A call body as entries logged it before visitors' bodies (no `visitor`) reads unchanged,
    /// and an account's body is written in the same bytes as then; a visitor's carries its key.
    #[test]
    fn a_call_body_logged_before_visitors_bodies_reads_unchanged() {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Before {
            mark: FileMark,
            uploader: String,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            sources: Vec<String>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            known: bool,
        }
        let before = Before {
            mark: FileMark::fixture(1, 5),
            uploader: "acct".into(),
            sources: Vec::new(),
            known: true,
        };
        let logged = crate::stored::entry(&before).unwrap();
        let read: CallBody = crate::stored::read(&logged).unwrap();
        assert_eq!(
            read,
            CallBody {
                mark: FileMark::fixture(1, 5),
                uploader: "acct".into(),
                visitor: None,
                sources: Vec::new(),
                known: true,
            }
        );
        assert_eq!(
            crate::stored::entry(&read).unwrap(),
            logged,
            "the same bytes"
        );
        let visitor = CallBody {
            uploader: link_uploader("l1"),
            visitor: Some("k1".into()),
            ..read
        };
        let again: CallBody =
            crate::stored::read(&crate::stored::entry(&visitor).unwrap()).unwrap();
        assert_eq!(again, visitor);
        assert_eq!(again.uploader, "link:l1");
    }

    /// An app entry this replica cannot decode (a later release's command) fails its
    /// batch and stops the group there: skipping it would leave the replica serving a
    /// state the others no longer have.
    #[test]
    fn an_entry_this_replica_cannot_decode_stops_the_group() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let later =
            raw_entry(&json!({ "op": "aCommandOfALaterRelease", "args": { "baseIndex": 1 } }));
        assert!(
            r.apply_stops(2, &later),
            "the batch committed: the replica skipped the entry and goes on"
        );
        assert_eq!(r.machine.state.last_index, 1, "the group stopped before it");
        let ok = file_call(1, 1, Status::Ok, vec![mark(1)], vec![]);
        assert!(!r.apply(2, &ok).conflict);
    }

    /// The error that stops the group on an entry it cannot decode never quotes the entry
    /// (as serde_json's `invalid type: string "…"` does): the node logs it at ERROR and as
    /// the group's stop reason, both of which ship to the operator's log.
    #[test]
    fn an_entry_that_does_not_decode_is_logged_without_its_contents() {
        const USER: &str = "alice@example.com";
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let mut entry = entry_value(&init(1));
        entry["args"]["base_index"] = json!(USER);
        let entry = raw_entry(&entry);
        let (committed, log) = crate::log_safe::tests::logged(|| {
            let state = r.engine.group_state(5);
            let mut tx = StateTx::new(&state);
            let _out = calimero_log::Machine::apply(&mut r.machine, 2, &entry, &mut tx);
            tx.commit().map_err(|e| format!("{e:#}"))
        });
        let stop = committed.expect_err("the group goes on past an entry it cannot decode");
        assert!(
            log.contains("an app entry this node cannot decode"),
            "{log}"
        );
        // Decoded in one pass, a field of the wrong type is the codec's error at its byte (the
        // buffered path of an internally tagged entry reported a data error).
        assert!(log.contains("a CBOR syntax error at byte"), "{log}");
        assert!(
            !log.contains(USER),
            "the operator's log carries the entry:\n{log}"
        );
        assert!(
            !stop.contains(USER),
            "the stop reason carries the entry: {stop}"
        );
    }

    #[test]
    fn an_ok_entry_records_its_files_and_a_failed_one_does_not() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(
            2,
            &file_call(1, 1, Status::Ok, vec![mark(1), mark(2)], vec![]),
        );
        assert_eq!(held(&r), sorted(vec![fid(1), fid(2)]));
        let _a = r.apply(3, &file_call(2, 1, Status::AppError, vec![mark(3)], vec![]));
        assert_eq!(
            held(&r),
            sorted(vec![fid(1), fid(2)]),
            "a failed run recorded a file"
        );
        // Built on a state that is no longer current: nothing applied.
        let stale = file_call(1, 1, Status::Ok, vec![mark(4)], vec![]);
        assert!(r.apply(4, &stale).conflict);
        assert_eq!(held(&r), sorted(vec![fid(1), fid(2)]));
    }

    /// A call that joins the files `parts` into one, stored as a ref under key `k`.
    fn join_call(base: u64, ts_ms: u64, parts: &[u8]) -> Vec<u8> {
        join_call_with(base, ts_ms, parts, Vec::new())
    }

    /// [`join_call`] whose diff also does `extra`.
    pub(super) fn join_call_with(
        base: u64,
        ts_ms: u64,
        parts: &[u8],
        extra: Vec<Write>,
    ) -> Vec<u8> {
        let (joined, mark) = joined_mark(parts);
        let diff = [vec![store_blob("k", joined)], extra].concat();
        let mut cmd: ComponentCmd = decode_entry(&call(base, None, diff)).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.ts_ms = ts_ms;
            c.outcome.files = vec![mark.clone()];
            c.outcome.joins = vec![JoinMark {
                id: mark.id,
                parts: parts.iter().map(|n| fid(*n)).collect(),
            }];
        }
        encode_entry(&cmd)
    }

    /// The marks of the files `parts`: whole segments but the last, which a join needs.
    pub(super) fn part_marks(parts: &[u8]) -> Vec<FileMark> {
        let last = parts.len().saturating_sub(1);
        (parts.iter().enumerate())
            .map(|(at, n)| FileMark {
                size: if at == last { 5 } else { SEGMENT_BYTES as u64 },
                ..mark(*n)
            })
            .collect()
    }

    /// The id and mark of the file that lists the single segments of files `parts`.
    fn joined_mark(parts: &[u8]) -> ([u8; 32], FileMark) {
        let segments: Vec<[u8; 32]> = parts.iter().map(|n| [*n; 32]).collect();
        let id = crate::files::file_id(&segments);
        let mark = FileMark {
            id: hex::encode(id),
            size: part_marks(parts).iter().map(|m| m.size).sum(),
            sha256: Bytes(vec![9; 32]),
            segments: segments.iter().map(hex::encode).collect(),
            content_type: None,
        };
        (id, mark)
    }

    #[test]
    fn a_join_refuses_a_part_a_stored_value_refers_to() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let made = file_call(
            1,
            1,
            Status::Ok,
            part_marks(&[1, 2]),
            vec![store_ref("a", 1)],
        );
        let _a = r.apply(2, &made);
        let before = held(&r);
        assert!(r.apply(3, &join_call(2, 2, &[1, 2])).conflict);
        assert_eq!(held(&r), before);
    }

    #[test]
    fn a_join_replaces_its_parts_with_a_file_that_lists_their_segments() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let made = file_call(1, 1, Status::Ok, part_marks(&[2, 1]), vec![]);
        let _a = r.apply(2, &made);
        let (joined, mark) = joined_mark(&[2, 1]);
        let _j = r.apply(3, &join_call(2, 2, &[2, 1]));
        assert_eq!(
            held(&r),
            std::slice::from_ref(&mark.id),
            "the parts are gone"
        );
        let blobs = &r.machine.state.component.blobs;
        assert_eq!(blobs.records[&joined].size, SEGMENT_BYTES as u64 + 5);
        assert!(blobs.holds_segment(&seg(1)) && blobs.holds_segment(&seg(2)));
        assert_eq!(
            blobs.records[&joined].file.segments,
            vec![seg(2), seg(1)],
            "in order"
        );
        assert!(
            queued(&r).is_empty(),
            "their quota is the joined file's, not refunded"
        );
        assert_eq!(
            r.machine.storage_stats().blob_bytes,
            SEGMENT_BYTES as u64 + 5,
            "the bytes are counted once"
        );
    }

    #[test]
    fn a_join_applied_again_changes_nothing() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &file_call(1, 1, Status::Ok, part_marks(&[1, 2]), vec![]));
        let join = join_call(2, 2, &[1, 2]);
        assert!(!r.apply(3, &join).conflict);
        let after = held(&r);
        assert!(
            r.apply(4, &join).conflict,
            "built on a state that has moved"
        );
        assert_eq!(held(&r), after);
        assert!(queued(&r).is_empty());
    }

    #[test]
    fn a_failed_run_joins_nothing() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &file_call(1, 1, Status::Ok, part_marks(&[1, 2]), vec![]));
        let ComponentCmd::Call(mut c) = decode_entry(&join_call(2, 2, &[1, 2])).unwrap() else {
            panic!("not a call");
        };
        c.outcome.status = Status::AppError;
        let _j = r.apply(3, &enc(&ComponentCmd::Call(c)).unwrap());
        assert_eq!(held(&r), sorted(vec![fid(1), fid(2)]));
    }

    #[test]
    fn a_join_of_files_received_from_apps_names_those_apps_as_origins() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &file_call(1, 1, Status::Ok, part_marks(&[1, 2]), vec![]));
        let b = &mut r.machine.state.component.blobs;
        let mut seal = |n: u8, from: &str| {
            let mut record = b.records[&FileMark::fixture_id(n)].clone();
            record.file.sources = vec![from.to_owned()];
            let _ = Arc::make_mut(&mut b.records).insert(FileMark::fixture_id(n), record);
        };
        seal(1, "app-b");
        seal(2, "app-a");
        let (joined, _) = joined_mark(&[1, 2]);
        let _j = r.apply(3, &join_call(2, 2, &[1, 2]));
        let sources = &r.machine.state.component.blobs.records[&joined]
            .file
            .sources;
        assert_eq!(sources, &["app-a", "app-b"]);
    }

    #[test]
    fn a_join_that_is_one_of_its_parts_keeps_it() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &file_call(1, 1, Status::Ok, vec![mark(1)], vec![]));
        let _j = r.apply(3, &join_call(2, 2, &[1]));
        assert_eq!(held(&r), [fid(1)]);
    }

    #[test]
    fn a_file_stored_as_a_blob_ref_survives_and_one_not_stored_is_forgotten() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        // One entry makes both files and stores a reference to the first.
        let made = file_call(
            1,
            1,
            Status::Ok,
            vec![mark(1), mark(2)],
            vec![store_ref("k", 1)],
        );
        let _a = r.apply(2, &made);
        let records = &r.machine.state.component.blobs.records;
        assert_eq!(
            records[&FileMark::fixture_id(1)].refs,
            1,
            "counted in the entry that made it"
        );
        // Just inside the idle time nothing is forgotten.
        let _a = r.apply(3, &file_call(2, BLOB_IDLE_MS, Status::Ok, vec![], vec![]));
        assert_eq!(held(&r), sorted(vec![fid(1), fid(2)]));
        assert!(queued(&r).is_empty());
        // Past it the unreferenced file goes and is queued for collection; the stored one stays.
        let _a = r.apply(
            4,
            &file_call(3, BLOB_IDLE_MS + 2, Status::Ok, vec![], vec![]),
        );
        assert_eq!(held(&r), [fid(1)]);
        assert_eq!(queued(&r), sorted(vec![fid(2)]));
    }

    fn file_cmd(n: u8, ts_ms: u64, key: Option<&str>) -> Vec<u8> {
        file_by(n, ts_ms, key, None)
    }

    fn file_by(n: u8, ts_ms: u64, key: Option<&str>, uploader: Option<&str>) -> Vec<u8> {
        enc(&ComponentCmd::File {
            mark: mark(n),
            ts_ms,
            key: key.map(str::to_owned),
            uploader: uploader.map(str::to_owned),
        })
        .unwrap()
    }

    #[test]
    fn a_file_record_without_segments_is_refused() {
        let whole = json!({ "sha256": "", "wrappedKey": "" });
        assert!(serde_json::from_value::<blobs::FileSeal>(whole).is_err());
        let listed = json!({ "sha256": "", "wrappedKey": "", "segments": [seg(1)] });
        assert_eq!(
            serde_json::from_value::<blobs::FileSeal>(listed)
                .unwrap()
                .uploader,
            None
        );
    }

    fn collected(ids: &[String]) -> Vec<u8> {
        enc(&ComponentCmd::BlobsCollected { ids: ids.to_vec() }).unwrap()
    }

    #[test]
    fn an_uploaded_file_is_held_idle_and_a_second_under_its_id_is_held_again() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let up = r.apply(2, &file_cmd(1, 5, Some("node:k")));
        assert_eq!(up.status, Status::Ok);
        assert_eq!(up.result["mark"]["id"], json!(fid(1)));
        assert_eq!(held(&r), [fid(1)]);
        let record = &r.machine.state.component.blobs.records[&FileMark::fixture_id(1)];
        assert!((record.refs, record.idle_since_ms) == (0, 5));
        // Its answer is what a retry under the key gets back.
        let kept = r
            .machine
            .component_replay(&Caller::System, "node:k")
            .unwrap();
        assert_eq!(kept.result["mark"]["id"], json!(fid(1)));
        // The same bytes uploaded again are that file, held idle from the second upload.
        assert_eq!(
            r.apply(3, &file_cmd(1, 6, Some("node:k2"))).status,
            Status::Ok
        );
        let record = &r.machine.state.component.blobs.records[&FileMark::fixture_id(1)];
        assert!((record.refs, record.idle_since_ms) == (0, 6));
        assert_eq!(held(&r), [fid(1)]);
    }

    #[test]
    fn collecting_files_answers_the_bytes_they_held_once() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &file_cmd(1, 1, None));
        let _a = r.apply(3, &file_cmd(2, 1, None));
        let _a = r.apply(
            4,
            &file_call(3, BLOB_IDLE_MS + 2, Status::Ok, vec![], vec![]),
        );
        let ids = queued(&r);
        assert_eq!(ids, sorted(vec![fid(1), fid(2)]));
        let freed = |a: Applied| a.result["freed"].as_u64().unwrap();
        assert_eq!(freed(r.apply(5, &collected(&ids))), 10);
        assert!(queued(&r).is_empty());
        assert_eq!(
            freed(r.apply(6, &collected(&ids))),
            0,
            "a repeat frees nothing"
        );
    }

    #[test]
    fn a_collected_blob_that_is_not_a_file_frees_no_quota() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &file_cmd(1, 1, None));
        let _a = r.apply(
            3,
            &file_call(2, BLOB_IDLE_MS + 2, Status::Ok, vec![], vec![]),
        );
        // A queued id that is no file's is no file's quota.
        r.machine.state.component.head.collect.push(fid(9));
        let a = r.apply(4, &collected(&[fid(9)]));
        assert_eq!(a.result["freed"], json!(0));
        assert_eq!(r.machine.state.component.head.collect_files.len(), 1);
    }

    #[test]
    fn a_file_whose_last_reference_goes_is_forgotten_after_the_idle_time() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(
            2,
            &file_call(
                1,
                1,
                Status::Ok,
                vec![mark(1)],
                vec![store_ref("a", 1), store_ref("b", 1)],
            ),
        );
        let t = 10 * BLOB_IDLE_MS;
        let _a = r.apply(3, &file_call(2, t, Status::Ok, vec![], vec![remove("a")]));
        let _a = r.apply(
            4,
            &file_call(3, t + BLOB_IDLE_MS + 1, Status::Ok, vec![], vec![]),
        );
        assert_eq!(held(&r), [fid(1)], "one reference is left");
        let _a = r.apply(
            5,
            &file_call(4, t + 1, Status::Ok, vec![], vec![remove("b")]),
        );
        let _a = r.apply(
            6,
            &file_call(5, t + BLOB_IDLE_MS, Status::Ok, vec![], vec![]),
        );
        assert_eq!(
            held(&r),
            [fid(1)],
            "idle only since the last reference went"
        );
        let later = t + 1 + BLOB_IDLE_MS + 1;
        let _a = r.apply(7, &file_call(6, later, Status::Ok, vec![], vec![]));
        assert!(held(&r).is_empty());
        assert_eq!(queued(&r), sorted(vec![fid(1)]));
    }

    #[test]
    fn the_stored_files_count_as_blob_bytes() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(
            2,
            &file_call(1, 1, Status::Ok, vec![mark(1), mark(2)], vec![]),
        );
        let stats = r.machine.storage_stats();
        assert_eq!(stats.blob_bytes, 2 * 5);
    }

    #[test]
    fn a_file_comes_back_with_its_seal_after_a_restore() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(
            2,
            &file_call(1, 1, Status::Ok, vec![mark(1)], vec![store_ref("k", 1)]),
        );
        calimero_log::Machine::restore(&mut r.machine, &[]).unwrap();
        let record = &r.machine.state.component.blobs.records[&FileMark::fixture_id(1)];
        let seal = &record.file;
        assert_eq!(seal.sha256, mark(1).sha256);
        assert_eq!((record.size, record.refs), (5, 1));
    }

    /// A call stamped `ts_ms` on `base`, which ended with `status` and `diff`.
    fn call_ending(base: u64, ts_ms: u64, status: Status, diff: Vec<Write>) -> Vec<u8> {
        let ComponentCmd::Call(mut entry) = decode_entry(&call(base, None, diff)).unwrap() else {
            panic!("not a call");
        };
        entry.ts_ms = ts_ms;
        entry.outcome.status = status;
        enc(&ComponentCmd::Call(entry)).unwrap()
    }

    /// The last write is the timestamp of the newest entry that wrote the app's
    /// data: a call that applied with a diff, an uploaded blob. `init`, a call that
    /// wrote nothing, one the app refused, a conflict and a timer tick leave it.
    /// It is kept in the head, so a restart reads it back.
    #[test]
    fn the_last_write_is_the_newest_writing_entrys_timestamp() {
        let mut r = Rig::new();
        assert!(!r.apply(1, &init(0)).conflict);
        assert_eq!(r.machine.last_write_ms(), None, "no write yet");
        assert!(
            !r.apply(2, &call_ending(1, 100, Status::Ok, vec![w("k", "v")]))
                .conflict
        );
        assert_eq!(r.machine.last_write_ms(), Some(100));
        assert!(
            !r.apply(3, &call_ending(2, 200, Status::Ok, vec![]))
                .conflict
        );
        assert!(
            !r.apply(4, &call_ending(3, 300, Status::AppError, vec![w("k", "x")]))
                .conflict
        );
        assert!(
            r.apply(5, &call_ending(1, 400, Status::Ok, vec![w("k", "y")]))
                .conflict
        );
        assert!(
            !r.apply(6, &tick(5, 500, Status::Ok, vec![w("t", "1")]))
                .conflict
        );
        assert_eq!(r.machine.last_write_ms(), Some(100), "none of those wrote");
        let upload = file_by(9, 600, None, None);
        assert_eq!(r.apply(7, &upload).status, Status::Ok);
        assert_eq!(r.machine.last_write_ms(), Some(600), "an upload writes");

        let mut again = AppMachine::new("app".into());
        calimero_log::Machine::attach(&mut again, r.engine.group_state(5));
        calimero_log::Machine::restore(&mut again, &[]).unwrap();
        assert_eq!(again.last_write_ms(), Some(600), "read back from the head");
    }

    /// A head written before the last write was kept reads with none and writes
    /// back the same bytes; one that has it reads back as written.
    #[test]
    fn a_head_from_before_the_last_write_reads_and_writes_as_it_did() {
        let before = serde_json::to_value(ComponentHead::default()).unwrap();
        assert!(before.get("lastWriteMs").is_none(), "{before}");
        let read: ComponentHead = serde_json::from_value(before.clone()).unwrap();
        assert_eq!(read.last_write_ms, 0);
        assert_eq!(serde_json::to_value(&read).unwrap(), before);

        let mut head = ComponentHead::default();
        head.note_write(42);
        head.note_write(7);
        let written = serde_json::to_value(&head).unwrap();
        assert_eq!(written["lastWriteMs"], json!(42), "never moves back");
        let back: ComponentHead = serde_json::from_value(written).unwrap();
        assert_eq!(back, head);
    }

    #[test]
    fn an_entry_without_files_decodes_and_applies() {
        let old = raw_entry(
            &json!({"op":"componentCall", "args": { "method":"m","args":null,
            "caller":{"kind":"account","account":"a"},"tsMs":1,"baseIndex":1,"idTerm":1,"idSeq":1,
            "outcome":{"status":"ok","result":null,"error":null,"diff":[],"events":[]} }}),
        );
        let ComponentCmd::Call(entry) = decode_entry(&old).unwrap() else {
            panic!("not a call");
        };
        assert!(entry.outcome.files.is_empty());
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        assert!(!r.apply(2, &old).conflict);
    }

    #[test]
    fn a_tick_for_a_slot_already_applied_changes_nothing() {
        let mut r = Rig::new();
        assert!(!r.apply(1, &init(0)).conflict);
        assert!(
            !r.apply(2, &tick(1, 2000, Status::Ok, vec![w("k", "v")]))
                .conflict
        );
        assert_eq!(r.machine.state.component.head.timers["beat"], 2000);
        // The same slot again (a second leader's proposal), and an older one.
        assert!(
            r.apply(3, &tick(2, 2000, Status::Ok, vec![w("k", "again")]))
                .conflict
        );
        assert!(
            r.apply(4, &tick(3, 1000, Status::Ok, vec![w("k", "again")]))
                .conflict
        );
        assert!(
            r.machine.view().get(b"k", false) == Ok(Some(b"v".to_vec())),
            "an applied slot ran again"
        );
        assert_eq!(r.machine.state.component.head.timers["beat"], 2000);
    }

    #[test]
    fn a_failed_tick_counts_as_applied_and_a_conflicted_one_does_not() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let failed = r.apply(2, &tick(1, 1000, Status::AppError, Vec::new()));
        assert_eq!(failed.status, Status::AppError);
        assert_eq!(
            r.machine.state.component.head.timers["beat"], 1000,
            "a failed tick counts as applied"
        );
        // Built on a state that is no longer current: not applied, the slot stays due.
        assert!(r.apply(3, &tick(1, 2000, Status::Ok, Vec::new())).conflict);
        assert_eq!(r.machine.state.component.head.timers["beat"], 1000);
        #[cfg(feature = "testing")]
        {
            let kept: Vec<_> = r
                .machine
                .ticks
                .iter()
                .map(|t| (t.timer.as_str(), t.scheduled_ms, t.applied.status.clone()))
                .collect();
            assert_eq!(kept, vec![("beat", 1000, Status::AppError)]);
        }
    }

    #[test]
    fn the_highest_id_is_kept_even_from_a_conflicted_entry() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let mut cmd: ComponentCmd = decode_entry(&call(1, None, Vec::new())).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.id_term = 5;
            c.id_seq = 9;
            c.base_index = 7; // not the app's last entry: a conflict
        }
        assert!(r.apply(2, &encode_entry(&cmd)).conflict);
        assert_eq!(r.machine.state.component.head.last_id, (5, 9));
        let _a = r.apply(3, &call(2, None, Vec::new()));
        assert_eq!(
            r.machine.state.component.head.last_id,
            (5, 9),
            "a lower id does not lower it"
        );
    }

    /// A restore's first entry moves the base of the ids past every term the
    /// restored state carries, so the new group's term 1 never reissues them;
    /// it never lowers a base already there.
    #[test]
    fn a_restored_state_makes_ids_past_its_highest_term() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let mut cmd: ComponentCmd = decode_entry(&call(1, None, Vec::new())).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.id_term = 5;
            c.id_seq = 9;
        }
        let _a = r.apply(2, &encode_entry(&cmd));
        assert_eq!(r.machine.state.component.head.id_term_base, 0);
        let restored = enc(&ComponentCmd::Restored { from_index: 2 }).unwrap();
        assert_eq!(entry_value(&restored)["op"], "componentRestored");
        let a = r.apply(3, &restored);
        assert_eq!(a.status, Status::Ok);
        assert_eq!(r.machine.state.component.head.id_term_base, 5);
        let head = serde_json::to_value(&r.machine.state.component.head).unwrap();
        assert_eq!(head["idTermBase"], 5);
        r.machine.state.component.head.id_term_base = 8;
        let _a = r.apply(4, &restored);
        assert_eq!(r.machine.state.component.head.id_term_base, 8);
    }

    #[test]
    fn a_view_keeps_its_version_while_apply_moves_on() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call(1, None, vec![w("k", "1")]));
        let held = r.machine.view();
        let _a = r.apply(3, &call(2, None, vec![w("k", "2")]));
        assert_eq!(held.get(b"k", false), Ok(Some(b"1".to_vec())));
        assert_eq!(r.machine.view().get(b"k", false), Ok(Some(b"2".to_vec())));
    }

    /// The persistent map answers every read as a `BTreeMap` does:
    /// the same values, ranges in the same order both ways, the same empty and
    /// unbounded ends, after the same writes and deletes.
    #[test]
    fn the_state_reads_as_the_ordered_map_it_replaced() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let key = |n: u64| -> Vec<u8> {
            let len = (n % 4) as usize;
            (0..len).map(|i| ((n >> (8 * i + 2)) % 5) as u8).collect()
        };
        let mut kv = Kv::default();
        let mut map = BTreeMap::new();
        for _ in 0..400 {
            let (k, v) = (key(next()), next().to_be_bytes().to_vec());
            if next() % 3 == 0 {
                assert_eq!(kv.remove(&k), map.remove(&k));
            } else {
                assert_eq!(kv.insert(k.clone(), v.clone()), map.insert(k, v));
            }
            let held = kv.clone();
            let (start, end) = (key(next()), key(next()));
            for (s, e) in [(&start, &end), (&start, &Vec::new()), (&end, &start)] {
                for reverse in [false, true] {
                    assert_eq!(
                        host::StateView::range(&held, s, e, reverse, false).collect::<Vec<_>>(),
                        host::StateView::range(&map, s, e, reverse, false).collect::<Vec<_>>(),
                        "[{s:?}, {e:?}) reverse {reverse}"
                    );
                }
            }
            assert_eq!(
                host::StateView::get(&held, &start, false),
                host::StateView::get(&map, &start, false)
            );
        }
        assert!(kv.iter().map(|(k, v)| (k.clone(), v.clone())).eq(map));
    }

    /// A write while a view holds the state costs about what one with no view
    /// does: apply shares the unchanged part of a large state with the view
    /// instead of copying all of it.
    #[test]
    fn a_write_under_a_view_does_not_copy_the_whole_state() {
        const KEYS: usize = 100_000;
        const WRITES: u64 = 30;
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let fill = (0..KEYS)
            .map(|n| w(&format!("key-{n:06}"), &"v".repeat(64)))
            .collect();
        let _f = r.apply(2, &call(1, None, fill));
        assert_eq!(r.machine.view().range(b"", b"", false, false).count(), KEYS);

        // Each write's median time, `viewing` with a view taken before each
        // write and held across it, as a replica serving steady reads does.
        let mut next = 3;
        let mut median_write = |r: &mut Rig, viewing: bool| {
            let keys = if viewing {
                WRITES..2 * WRITES
            } else {
                0..WRITES
            };
            let mut times = keys
                .map(|n| {
                    let key = format!("key-{n:06}");
                    let held = viewing.then(|| r.machine.view());
                    let cmd = call(next - 1, None, vec![w(&key, "new")]);
                    let start = std::time::Instant::now();
                    assert!(!r.apply(next, &cmd).conflict);
                    let took = start.elapsed();
                    next += 1;
                    if let Some(held) = held {
                        let before = held.get(key.as_bytes(), false).unwrap().map(|v| v.len());
                        assert_eq!(before, Some(64), "the view moved with the write");
                    }
                    took
                })
                .collect::<Vec<_>>();
            times.sort();
            times[times.len() / 2]
        };
        let alone = median_write(&mut r, false);
        let viewed = median_write(&mut r, true);
        assert!(
            viewed < alone * 5 + std::time::Duration::from_millis(2),
            "a write under a view took {viewed:?}, one with no view {alone:?}"
        );
        let view = r.machine.view();
        assert_eq!(view.get(b"key-000000", false), Ok(Some(b"new".to_vec())));
        assert_eq!(view.range(b"", b"", false, false).count(), KEYS);
    }

    fn with_ts(raw: &[u8], ts_ms: u64) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(raw).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.ts_ms = ts_ms;
        }
        encode_entry(&cmd)
    }

    /// A keyed call at `ts_ms` on base `base`, as account `a`.
    fn call_at(base: u64, key: &str, ts_ms: u64) -> Vec<u8> {
        with_ts(&call(base, Some(key), Vec::new()), ts_ms)
    }

    fn honoured(r: &Rig, key: &str) -> bool {
        r.machine
            .component_replay(
                &Caller::Account {
                    account: "a".into(),
                },
                key,
            )
            .is_some()
    }

    /// On a component, a `node:` key is honoured for 10 minutes of entry time, a
    /// caller's own key for 24 hours, judged by the newest applied entry's timestamp
    /// (with the per-class floors at zero).
    #[test]
    fn idempotency_records_are_kept_by_time_class() {
        const MIN: u64 = 60 * 1000;
        const HOUR: u64 = 60 * MIN;
        let mut r = Rig::new();
        r.machine.idem_limits.keep = [0, 0];
        let t0 = 1_000;
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call_at(1, "mine", t0));
        let _a = r.apply(3, &call_at(2, "node:c-retry", t0));
        assert!(honoured(&r, "mine") && honoured(&r, "node:c-retry"));
        // Nine minutes on: both still honoured.
        let _a = r.apply(4, &call_at(3, "x1", t0 + 9 * MIN));
        assert!(honoured(&r, "node:c-retry"));
        // Eleven minutes on, by an entry without a key: the node key is gone.
        let _a = r.apply(5, &with_ts(&call(4, None, Vec::new()), t0 + 11 * MIN));
        assert!(
            !honoured(&r, "node:c-retry"),
            "a node key outlived 10 minutes"
        );
        assert!(honoured(&r, "mine"));
        // 23 hours on: the caller's key is still honoured; past 24 hours, gone.
        let _a = r.apply(6, &call_at(5, "x2", t0 + 23 * HOUR));
        assert!(honoured(&r, "mine"), "a caller key dropped before 24 hours");
        let _a = r.apply(7, &call_at(6, "x3", t0 + 24 * HOUR + 1));
        assert!(!honoured(&r, "mine"), "a caller key outlived 24 hours");
        assert!(honoured(&r, "x3"));
    }

    /// The idempotency cap (scaled down here to 3 records through `Limits::cap`; the real
    /// one is 100,000): past it `node:` records go first, then the oldest
    /// caller record.
    #[test]
    fn the_idempotency_cap_drops_node_keys_first_then_the_oldest() {
        let mut r = Rig::new();
        r.machine.idem_limits = crate::idempotency::Limits {
            keep: [0, 0],
            cap: 3,
            ..crate::idempotency::Limits::default()
        };
        let _i = r.apply(1, &init(0));
        for (n, key) in ["k1", "node:k2", "k3", "node:k4", "k5"].iter().enumerate() {
            let index = n as u64 + 2;
            let _a = r.apply(index, &call_at(index - 1, key, 1_000));
        }
        let kept: Vec<&str> = ["k1", "node:k2", "k3", "node:k4", "k5"]
            .into_iter()
            .filter(|k| honoured(&r, k))
            .collect();
        assert_eq!(kept, vec!["k1", "k3", "k5"]);
        // No `node:` record left: the oldest caller record goes.
        let _a = r.apply(7, &call_at(6, "k6", 1_000));
        let kept: Vec<&str> = ["k1", "k3", "k5", "k6"]
            .into_iter()
            .filter(|k| honoured(&r, k))
            .collect();
        assert_eq!(kept, vec!["k3", "k5", "k6"]);
    }

    /// A rolling upgrade lowered the cap while an app held more records than the new
    /// one: the first entries under the new cap drop the excess a bounded number per
    /// entry (scaled down: 60 records kept under the old limits, then a cap of 10 and a
    /// step of 7), never more per entry, and the rest carries over until the app is
    /// under the cap. The newest stay.
    #[test]
    fn records_over_the_new_cap_drain_a_bounded_number_per_entry() {
        let mut r = Rig::new();
        r.machine.idem_limits = crate::idempotency::Limits {
            keep: [0, 0],
            cap: 1_000_000,
            step: u64::MAX,
        };
        let _i = r.apply(1, &init(0));
        for n in 0..60u64 {
            let index = n + 2;
            let _a = r.apply(index, &call_at(index - 1, &format!("k{n}"), 1_000 + n));
        }
        let held = |r: &Rig| {
            let rings = r.machine.state.component.head.idempotency;
            rings.iter().map(|g| g.next - g.first).sum::<u64>()
        };
        assert_eq!(held(&r), 60);
        // The new release: a cap of 10, at most 7 dropped per entry.
        r.machine.idem_limits = crate::idempotency::Limits {
            keep: [0, 0],
            cap: 10,
            step: 7,
        };
        let mut index = 62;
        let mut entries = 0;
        while held(&r) > 10 && entries < 50 {
            let before = held(&r);
            let _a = r.apply(index, &with_ts(&call(index - 1, None, Vec::new()), 2_000));
            assert!(
                before - held(&r) <= 7,
                "one entry dropped {} records",
                before - held(&r)
            );
            index += 1;
            entries += 1;
        }
        assert_eq!(held(&r), 10, "the excess never drained");
        assert!(entries >= 7, "drained in {entries} entries");
        assert!(honoured(&r, "k59"));
        assert!(!honoured(&r, "k0"));
    }

    /// A burst of keyless calls (`node:` keys) past the cap never
    /// evicts a caller's own record, even when the caller class is above its floor:
    /// `node:` records go first (scaled: cap 6, floors 2 caller / 1 node, 4 caller
    /// records, then 20 `node:` keys).
    #[test]
    fn a_burst_of_node_keys_does_not_evict_callers_records_above_their_floor() {
        let mut r = Rig::new();
        r.machine.idem_limits = crate::idempotency::Limits {
            keep: [2, 1],
            cap: 6,
            ..crate::idempotency::Limits::default()
        };
        let _i = r.apply(1, &init(0));
        let mine = ["c0", "c1", "c2", "c3"];
        for (n, key) in mine.iter().enumerate() {
            let index = n as u64 + 2;
            let _a = r.apply(index, &call_at(index - 1, key, 1_000 + n as u64));
        }
        for n in 0..20u64 {
            let index = n + 6;
            let _a = r.apply(
                index,
                &call_at(index - 1, &format!("node:c-{n}"), 2_000 + n),
            );
        }
        for key in mine {
            assert!(
                honoured(&r, key),
                "{key}: a caller's record was evicted by node: keys"
            );
        }
    }

    /// A call with `key` and two events of `bytes` each, its entry marked `ring_events` or not.
    fn call_with_events(base: u64, key: &str, bytes: usize, ring_events: bool) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(&call(base, Some(key), Vec::new())).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.ring_events = ring_events;
            c.outcome.events = (0..2)
                .map(|n| EventOut {
                    kind: format!("Set{n}"),
                    data: json!({ "value": "v".repeat(bytes) }),
                    audience: Audience::All,
                    visitor: None,
                })
                .collect();
        }
        encode_entry(&cmd)
    }

    /// The stored idempotency record of account `a`'s `key`.
    fn stored_record(r: &Rig, key: &str) -> IdemRecord {
        let who = Caller::Account {
            account: "a".into(),
        };
        let group = r.machine.state.kv.group().unwrap();
        let raw = group
            .get_hidden(rows::CIDEM, idem_key(&who, key).as_bytes())
            .unwrap();
        crate::stored::read(&raw).unwrap()
    }

    fn replayed_events(r: &Rig, key: &str) -> Vec<String> {
        let who = Caller::Account {
            account: "a".into(),
        };
        let applied = r.machine.component_replay(&who, key).unwrap();
        applied.events.iter().map(|e| e.kind.clone()).collect()
    }

    /// A `node:` key's record of an entry marked `ring_events` keeps where the call's events
    /// sit in the event ring, not a second copy of them, and its replay answers the same events,
    /// read back from the ring. Each event is then stored once
    /// ([Idempotency](https://calimero-network.github.io/core/protocol/write-path/#idempotency)).
    #[test]
    fn a_node_keys_record_points_at_the_event_ring_and_replays_its_events() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call_with_events(1, "node:c-old", 1_000, false));
        let _b = r.apply(3, &call_with_events(2, "node:c-new", 1_000, true));
        // A later call's events, so the replay must pick out its own.
        let _c = r.apply(4, &call_with_events(3, "node:c-next", 1_000, true));

        let old = stored_record(&r, "node:c-old");
        assert_eq!(
            old.applied.events.len(),
            2,
            "an unmarked entry keeps its copy"
        );
        assert_eq!(old.ring, None);
        let new = stored_record(&r, "node:c-new");
        assert!(new.applied.events.is_empty(), "the copy is gone");
        assert_eq!(new.ring, Some(RingSpan { first: 2, count: 2 }));
        let size = |rec: &IdemRecord| crate::stored::row(rec).unwrap().len();
        assert!(
            size(&new) + 2_000 < size(&old),
            "{} bytes against {}",
            size(&new),
            size(&old)
        );

        assert_eq!(replayed_events(&r, "node:c-new"), ["Set0", "Set1"]);
        assert_eq!(replayed_events(&r, "node:c-next"), ["Set0", "Set1"]);
        let applied = r
            .machine
            .component_replay(
                &Caller::Account {
                    account: "a".into(),
                },
                "node:c-new",
            )
            .unwrap();
        assert_eq!(applied.index, 3);
        assert_eq!(
            applied.events[0].data["value"].as_str().unwrap().len(),
            1_000
        );
    }

    /// A retry that comes after the event ring dropped the call's events still answers the call's
    /// status and index, with only the events the ring holds, never another call's.
    #[test]
    fn a_node_keys_replay_answers_without_the_events_the_ring_dropped() {
        let mut r = Rig::new();
        let later = |base: u64, key: &str, count: usize| {
            let mut cmd: ComponentCmd =
                decode_entry(&call_with_events(base, key, 1, true)).unwrap();
            if let ComponentCmd::Call(c) = &mut cmd {
                c.outcome.events = vec![c.outcome.events[0].clone(); count];
            }
            encode_entry(&cmd)
        };
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call_with_events(1, "node:c-early", 1, true));

        let _b = r.apply(3, &later(2, "node:c-fill", crate::app::EVENT_RING - 1));
        assert_eq!(replayed_events(&r, "node:c-early"), ["Set1"]);

        let _c = r.apply(4, &later(3, "node:c-last", 1));
        assert!(replayed_events(&r, "node:c-early").is_empty());
        let who = Caller::Account {
            account: "a".into(),
        };
        let applied = r.machine.component_replay(&who, "node:c-early").unwrap();
        assert_eq!((applied.status, applied.index), (Status::Ok, 2));
    }

    /// A caller's own key keeps its copy of the events even on a marked entry: its record lives
    /// 24 hours, past what the event ring holds.
    #[test]
    fn a_callers_record_keeps_its_events_on_a_marked_entry() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call_with_events(1, "mine", 10, true));
        let rec = stored_record(&r, "mine");
        assert_eq!(rec.applied.events.len(), 2);
        assert_eq!(rec.ring, None);
        assert_eq!(replayed_events(&r, "mine"), ["Set0", "Set1"]);
    }

    /// A call at `ts_ms` under `key`, its receipt pointing at the ring, that emits an event of
    /// each of `sizes` bytes and stamps `budget`.
    fn emitting(
        base: u64,
        (key, ts_ms): (Option<&str>, u64),
        sizes: &[usize],
        budget: Option<u64>,
    ) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(&call(base, key, Vec::new())).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.ts_ms = ts_ms;
            c.ring_events = true;
            c.event_budget = budget;
            c.outcome.events = (sizes.iter())
                .map(|bytes| EventOut {
                    kind: "Set".to_owned(),
                    data: json!("v".repeat(*bytes)),
                    audience: Audience::All,
                    visitor: None,
                })
                .collect();
        }
        encode_entry(&cmd)
    }

    /// `cmd`, its receipt keeping a copy of its events: a call from before `ringReplayEvents`.
    fn copied(cmd: &[u8]) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(cmd).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.ring_events = false;
        }
        encode_entry(&cmd)
    }

    /// `cmd` with an action refused at once: its `ActionFailed` event goes ahead of the entry's own.
    fn refusing(cmd: &[u8]) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(cmd).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            let action = ActionOut {
                id: "same".into(),
                method: "work".into(),
                args: json!({}),
            };
            c.outcome.actions = vec![action.clone(), action];
        }
        encode_entry(&cmd)
    }

    /// Replaces every row of `to` with those of `from`, as a snapshot install does.
    fn install_into(from: &Rig, to: &mut Rig) {
        let state = to.engine.group_state(5);
        let mut tx = StateTx::new(&state);
        for (k, _) in state_rows(to) {
            tx.delete(k);
        }
        for (k, v) in state_rows(from) {
            tx.put(k, v);
        }
        tx.commit().unwrap();
        calimero_log::Machine::restore(&mut to.machine, &[]).unwrap();
    }

    /// The entries whose events the ring holds, one per event.
    fn ring(r: &Rig) -> Vec<u64> {
        r.machine.events_from(0).iter().map(|e| e.index).collect()
    }

    /// The stored bytes of the events the ring holds.
    fn ring_bytes(r: &Rig) -> u64 {
        (r.machine.events_from(0).iter())
            .map(|e| crate::stored::row(e).unwrap().len() as u64)
            .sum()
    }

    /// Every row of the app's group, as the state digest is taken over them.
    fn state_rows(r: &Rig) -> Vec<(Vec<u8>, Vec<u8>)> {
        calimero_log::testing::portable_rows(&r.engine.group_state(5)).unwrap()
    }

    /// Past its byte limit the ring drops its oldest events, on the entry that stamps the limit
    /// and on later ones that do not, and its total stays the bytes it holds.
    #[test]
    fn the_event_ring_drops_its_oldest_events_past_the_byte_limit() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1), &[1_000], Some(3_500)));
        for index in 3..=4 {
            let _a = r.apply(index, &emitting(index - 1, (None, 1), &[1_000], None));
        }
        assert_eq!(ring(&r), [2, 3, 4], "under the limit nothing goes");
        let _a = r.apply(5, &emitting(4, (None, 1), &[1_000], None));
        assert_eq!(ring(&r), [3, 4, 5]);
        let _a = r.apply(6, &emitting(5, (None, 1), &[10, 10], None));
        assert_eq!(ring(&r), [3, 4, 5, 6, 6]);
        let _a = r.apply(7, &emitting(6, (None, 1), &[1_000; 3], None));
        assert_eq!(ring(&r), [6, 6, 7, 7, 7], "as much goes as it added");
        assert_eq!(
            r.machine.state.ring_bytes.unwrap().total,
            ring_bytes(&r),
            "the total is what the ring holds"
        );
    }

    /// The count limit still holds under a byte limit that is never reached, and what it drops
    /// leaves the byte total.
    #[test]
    fn the_event_ring_still_drops_past_its_count() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1), &[500; 3], Some(u64::MAX)));
        let fill = vec![1; crate::app::EVENT_RING - 1];
        let _b = r.apply(3, &emitting(2, (None, 1), &fill, None));
        let held = ring(&r);
        assert_eq!(
            (held.len(), held[0], held[1]),
            (crate::app::EVENT_RING, 2, 3)
        );
        assert_eq!(r.machine.state.ring_bytes.unwrap().total, ring_bytes(&r));
    }

    /// Events a live `node:` receipt points at stay past the byte limit, so its retry answers all
    /// of them; the first entry after the receipt expires drops them, though the class's floor
    /// still keeps the receipt.
    #[test]
    fn a_live_receipt_holds_its_events_past_the_byte_limit() {
        let ttl = idempotency::ttl_ms(1);
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1_000), &[1_000], Some(1_500)));
        // A receipt with no events in front of the one that holds some.
        let _b = r.apply(3, &emitting(2, (Some("node:c-none"), 1_000), &[], None));
        let kept = emitting(3, (Some("node:c-kept"), 1_000), &[1_000; 3], None);
        let _c = r.apply(4, &kept);
        assert_eq!(ring(&r), [2, 4, 4, 4], "one receipt a step: not all seen");
        let _d = r.apply(5, &emitting(4, (None, 999 + ttl), &[1_000], None));
        assert_eq!(
            ring(&r),
            [4, 4, 4, 5],
            "only what no receipt points at goes"
        );
        assert_eq!(replayed_events(&r, "node:c-kept").len(), 3);

        let _e = r.apply(6, &emitting(5, (None, 1_000 + ttl), &[], None));
        assert!(honoured(&r, "node:c-kept"), "the floor keeps the receipt");
        assert_eq!(ring(&r), [4, 4, 5], "an entry that adds nothing drops one");
        for index in 7..=8 {
            let _f = r.apply(index, &emitting(index - 1, (None, 1_000 + ttl), &[], None));
        }
        assert_eq!(ring(&r), [5]);
    }

    /// An event larger than the whole limit empties nothing but what is older than it: the newest
    /// event always stays, and goes once a newer one is there.
    #[test]
    fn an_event_larger_than_the_byte_limit_stays_while_it_is_the_newest() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1), &[100], Some(1_000)));
        let _b = r.apply(3, &emitting(2, (None, 1), &[5_000], None));
        assert_eq!(ring(&r), [3]);
        let _c = r.apply(4, &emitting(3, (None, 1), &[100], None));
        assert_eq!(ring(&r), [4]);
        assert_eq!(r.machine.state.ring_bytes.unwrap().total, ring_bytes(&r));
    }

    /// An app from before the limit has no total: from the first stamped entry on, its ring is
    /// counted from the newest event back until it is over, then the oldest go, a step per entry
    /// of each. An entry with no stamp changes nothing, however large the ring.
    #[test]
    fn an_old_apps_ring_is_counted_and_trimmed_a_step_per_entry() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        for index in 2..=11 {
            let _a = r.apply(index, &emitting(index - 1, (None, 1), &[1_000], None));
        }
        assert_eq!(ring(&r).len(), 10);
        let head = r.machine.state.kv.group().unwrap().get(rows::HEAD).unwrap();
        assert!(
            !head.windows(9).any(|w| w == b"ringBytes"),
            "an app with no limit keeps the head it had"
        );

        let _s = r.apply(12, &emitting(11, (None, 1), &[], Some(2_500)));
        let at = |r: &Rig| {
            let counted_from = r.machine.state.ring_bytes.unwrap().counted_from;
            (counted_from, ring(r).len())
        };
        let mut steps = vec![at(&r)];
        for index in 13..=21 {
            let _a = r.apply(index, &emitting(index - 1, (None, 1), &[], None));
            steps.push(at(&r));
        }
        assert_eq!(steps[..4], [(9, 10), (8, 10), (7, 9), (7, 8)]);
        assert_eq!(ring(&r), [10, 11]);
        assert_eq!(r.machine.state.ring_bytes.unwrap().total, ring_bytes(&r));
    }

    /// Every way a replica gets through one log ends on the same rows: entry by entry, in one
    /// batch, and restarted between entries, across the first fill, a held and an expired
    /// receipt, a changed limit, a tick's stamp and a refused entry's, which counts for nothing.
    #[test]
    fn replicas_and_a_replay_trim_the_event_ring_alike() {
        let ttl = idempotency::ttl_ms(1);
        let mut stamped: ComponentCmd =
            decode_entry(&tick(9, 3 * ttl, Status::Ok, vec![])).unwrap();
        if let ComponentCmd::Tick(t) = &mut stamped {
            t.event_budget = Some(1_200);
        }
        let cmds = [
            init(0),
            emitting(1, (Some("node:c-old"), 1_000), &[900; 6], None),
            emitting(1, (None, 1_000), &[], Some(1)),
            emitting(3, (Some("mine"), 1_000), &[700], Some(4_000)),
            emitting(4, (Some("node:c-new"), 2_000), &[800; 2], None),
            emitting(5, (None, 1_500 + ttl), &[600], None),
            emitting(6, (None, 2_000 + ttl), &[500], None),
            emitting(7, (None, 2_100 + ttl), &[400; 4], Some(2_500)),
            emitting(8, (None, 2_200 + ttl), &[], None),
            encode_entry(&stamped),
        ];
        let quiet = (10..30).map(|base| emitting(base, (None, 3 * ttl), &[], None));
        let cmds: Vec<_> = cmds.into_iter().chain(quiet).collect();
        let mut one_by_one = Rig::new();
        let mut restarted = Rig::new();
        for (cmd, index) in cmds.iter().zip(1..) {
            let a = one_by_one.apply(index, cmd);
            assert_eq!(a.conflict, index == 3, "entry {index}: {a:?}");
            let limited = one_by_one.machine.state.ring_bytes.is_some();
            assert_eq!(limited, index > 3, "entry {index}");
            let _a = restarted.apply(index, cmd);
            restarted.machine = AppMachine::new("app".into());
            let state = restarted.engine.group_state(5);
            calimero_log::Machine::attach(&mut restarted.machine, state);
            calimero_log::Machine::restore(&mut restarted.machine, &[]).unwrap();
            assert_eq!(state_rows(&restarted), state_rows(&one_by_one), "{index}");
        }
        let mut batched = Rig::new();
        let _a = batched.apply_batch(1, &cmds);
        assert_eq!(state_rows(&batched), state_rows(&one_by_one));
        let limit = one_by_one.machine.state.ring_bytes.unwrap();
        assert_eq!(
            (limit.budget, limit.total),
            (1_200, ring_bytes(&one_by_one))
        );
        assert_eq!(ring(&one_by_one), [8, 8]);
    }

    /// A subscriber is told when the ring dropped an event it asks for, and never when everything
    /// from its entry on is there, even with no event of that entry.
    #[test]
    fn a_subscriber_behind_the_event_ring_is_told() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1), &[1_000], None));
        assert!(!r.machine.events_dropped_since(0), "nothing was dropped");
        let _b = r.apply(3, &emitting(2, (None, 1), &[1_000; 2], Some(1_500)));
        let _c = r.apply(4, &emitting(3, (None, 1), &[10], None));
        let _q = r.apply(5, &emitting(4, (None, 1), &[], None));
        assert_eq!(ring(&r), [3, 4], "entry 3 lost one of its two events");
        for (from, told) in [(0, true), (2, true), (3, true), (4, false), (9, false)] {
            assert_eq!(r.machine.events_dropped_since(from), told, "from {from}");
        }
        let _d = r.apply(6, &emitting(5, (None, 1), &[], None));
        let _e = r.apply(7, &emitting(6, (None, 1), &[1_450], None));
        assert_eq!(ring(&r), [7]);
        for (from, told) in [(4, true), (5, false), (6, false)] {
            assert_eq!(r.machine.events_dropped_since(from), told, "from {from}");
        }
    }

    /// An open stream reads each event once and in order, and is told only of dropped events it
    /// had yet to send.
    #[test]
    fn a_stream_reads_on_from_its_place_in_the_event_ring() {
        let mut r = Rig::new();
        let read = |r: &Rig, next: &mut u64| {
            let unsent = r.machine.events_since(3, *next, u32::MAX);
            *next = unsent.next;
            let entries: Vec<u64> = unsent.events.iter().map(|e| e.index).collect();
            (unsent.missing, entries)
        };
        let mut next = 0;
        assert_eq!(read(&r, &mut next), (false, vec![]), "nothing applied");
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1), &[1_000], Some(2_500)));
        assert_eq!(
            read(&r, &mut next),
            (false, vec![]),
            "before its first entry"
        );
        let _b = r.apply(3, &emitting(2, (None, 1), &[1_000; 2], None));
        assert_eq!(read(&r, &mut next), (false, vec![3, 3]));
        assert_eq!(read(&r, &mut next), (false, vec![]), "sent once");
        let _c = r.apply(4, &emitting(3, (None, 1), &[1_000], None));
        assert!(r.machine.events_dropped_since(3), "a sent one is gone");
        assert_eq!(read(&r, &mut next), (false, vec![4]));
        let _d = r.apply(5, &emitting(4, (None, 1), &[1_000], None));
        let _e = r.apply(6, &emitting(5, (None, 1), &[1_000], None));
        let _f = r.apply(7, &emitting(6, (None, 1), &[1_000], None));
        assert_eq!(read(&r, &mut next), (true, vec![6, 7]), "without entry 5's");
        assert_eq!(read(&r, &mut next), (false, vec![]), "told once");

        let _g = r.apply(8, &emitting(7, (None, 1), &[10; 3], None));
        let state = r.engine.group_state(5);
        let mut tx = StateTx::new(&state);
        let middle = r.machine.state.events_next - 2;
        tx.put(rows::event(middle), b"not an event".to_vec());
        tx.commit_unsynced().unwrap();
        assert_eq!(
            read(&r, &mut next),
            (true, vec![8, 8]),
            "one does not read back"
        );
        assert_eq!(read(&r, &mut next), (false, vec![]));
    }

    /// Secrets that do not read are never taken for none.
    #[test]
    fn a_secrets_row_that_does_not_read_is_an_error() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        assert!(r.machine.try_instance_secrets().unwrap().is_empty());
        let state = r.engine.group_state(5);
        let mut tx = StateTx::new(&state);
        tx.put_hidden(rows::CSECRET, SECRETS_ROW, b"not secrets");
        tx.commit_unsynced().unwrap();
        assert!(r.machine.try_instance_secrets().is_err());
    }

    /// A stream reads at most so many stored bytes at once, and goes on where it stopped.
    #[test]
    fn a_stream_reads_the_event_ring_in_batches_of_bounded_bytes() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let half = crate::app::MAX_EVENTS_READ_BYTES * 2 / 5;
        let sizes = [half, half, half, half * 3, 1];
        let _a = r.apply(2, &emitting(1, (None, 1), &sizes, Some(u64::MAX)));
        let (mut next, mut batches) = (0, Vec::new());
        while next < r.machine.state.events_next {
            let unsent = r.machine.events_since(0, next, u32::MAX);
            assert!(!unsent.missing);
            next = unsent.next;
            batches.push(unsent.events.len());
        }
        assert_eq!(batches, [2, 1, 1, 1], "one past the limit goes alone");
    }

    /// Makes the state in `r` what a backup of it seeds a new group with.
    fn seed_from_itself(r: &mut Rig) {
        let state = r.engine.group_state(5);
        let mut tx = StateTx::new(&state);
        for (key, value) in state_rows(r) {
            match crate::app::restored_row(&key, value, Some(crate::app::EVENT_RING_BYTES)).unwrap()
            {
                Some(value) => tx.put(key, value),
                None => drop(tx.take(key)),
            }
        }
        tx.commit_unsynced().unwrap();
        calimero_log::Machine::restore(&mut r.machine, &[]).unwrap();
    }

    /// A restored app starts with none of the backup's events: a stream gets only the new log's,
    /// whatever their indexes, a receipt of before answers without its own, and the ring's
    /// limits hold as before.
    #[test]
    fn a_restored_app_starts_with_an_empty_event_ring() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1), &[1_000], Some(3_500)));
        for index in 3..=6 {
            let _a = r.apply(index, &emitting(index - 1, (None, 1), &[1_000], None));
        }
        let _b = r.apply(7, &call_with_events(6, "node:c-old", 10, true));
        assert_eq!(replayed_events(&r, "node:c-old"), ["Set0", "Set1"]);
        let end = r.machine.state.events_next;

        seed_from_itself(&mut r);
        assert!(ring(&r).is_empty());
        assert_eq!(r.machine.state.events_next, end, "places go on");
        let told = |r: &Rig| [0, 1, 3].map(|from| r.machine.events_dropped_since(from));
        assert_eq!(told(&r), [true, false, false], "only from before the log");

        let restored = encode_entry(&ComponentCmd::Restored { from_index: 7 });
        let _r = r.apply(2, &restored);
        for index in 3..=5 {
            let _a = r.apply(index, &emitting(index - 1, (None, 1), &[1_000], None));
        }
        assert_eq!(ring(&r), [3, 4, 5]);
        assert!(replayed_events(&r, "node:c-old").is_empty());
        let _a = r.apply(6, &emitting(5, (None, 1), &[1_000], None));
        assert_eq!(ring(&r), [4, 5, 6], "the byte limit holds");
        assert_eq!(r.machine.state.ring_bytes.unwrap().total, ring_bytes(&r));
        let fill = vec![1; crate::app::EVENT_RING];
        let _a = r.apply(7, &emitting(6, (None, 1), &fill, Some(u64::MAX)));
        assert_eq!(ring(&r), vec![7; crate::app::EVENT_RING], "and the count");
    }

    /// A backup from before the byte limit: the restored app has it from the start, so a stream
    /// from its first entry is not told of events it never missed.
    #[test]
    fn an_app_restored_from_before_the_byte_limit_missed_nothing() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &emitting(1, (None, 1), &[1_000], None));
        assert!(r.machine.state.ring_bytes.is_none());
        seed_from_itself(&mut r);
        let told = [0, 1, 3].map(|from| r.machine.events_dropped_since(from));
        assert_eq!(told, [true, false, false]);
        assert_eq!(r.machine.event_budget_to_stamp(), None);
    }

    /// An entry's `ActionFailed` event goes ahead of its own events: a subscriber is told when
    /// only that one was dropped, or its client never learns that the action failed.
    #[test]
    fn a_subscriber_is_told_of_a_dropped_action_failure() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &refusing(&emitting(1, (None, 1), &[1_000], None)));
        assert_eq!(r.machine.events_from(0)[0].kind, "ActionFailed");
        let budget = ring_bytes(&r) - 1;
        let _b = r.apply(3, &emitting(2, (None, 1), &[], Some(budget)));
        let _c = r.apply(4, &emitting(3, (None, 1), &[], None));
        assert_eq!(ring(&r), [2], "only the failure is gone");
        assert!(r.machine.events_dropped_since(2));
        assert!(!r.machine.events_dropped_since(3));
    }

    /// A ring that dropped events by count before the byte limit does not know which: the entry
    /// of its oldest event counts as cut. A drop by count under the limit is known again.
    #[test]
    fn a_subscriber_is_told_of_events_dropped_by_count() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &refusing(&emitting(1, (None, 1), &[1], None)));
        let fill = vec![1; crate::app::EVENT_RING - 1];
        let _b = r.apply(3, &emitting(2, (None, 1), &fill, None));
        let told = |r: &Rig| [2, 3, 4].map(|from| r.machine.events_dropped_since(from));
        assert_eq!(ring(&r)[..2], [2, 3], "only the failure is gone");
        assert_eq!(told(&r), [true, false, false]);
        let _c = r.apply(4, &emitting(3, (None, 1), &[], Some(u64::MAX)));
        assert_eq!(told(&r), [true, false, false], "the limit drops nothing");
        let _d = r.apply(5, &emitting(4, (None, 1), &[1], None));
        assert_eq!(ring(&r)[0], 3, "entry 2 is gone, entry 3 whole");
        assert_eq!(told(&r), [true, false, false]);
        let _e = r.apply(6, &emitting(5, (None, 1), &[1], None));
        assert_eq!(told(&r), [true, true, false]);
    }

    /// While an entry may not look at every receipt, nothing is trimmed: one it did not reach may
    /// hold the oldest event. Each entry goes on where the last stopped.
    #[test]
    fn nothing_is_trimmed_until_every_receipt_was_looked_at() {
        let mut r = Rig::new();
        r.machine.idem_limits.step = 2;
        let _i = r.apply(1, &init(0));
        for index in 2..=6 {
            let key = format!("node:c-{index}");
            let _a = r.apply(index, &emitting(index - 1, (Some(&key), 1), &[], None));
        }
        let _a = r.apply(7, &emitting(6, (None, 1), &[40_000; 4], None));
        let _b = r.apply(8, &emitting(7, (None, 1), &[], Some(100_000)));
        let mut held = Vec::new();
        for index in 9..=13 {
            let _c = r.apply(index, &emitting(index - 1, (None, 1), &[], None));
            held.push(ring(&r).len());
        }
        // Counted over at entry 10, which looks at two of the five receipts, as entry 11 does.
        assert_eq!(held, [4, 4, 4, 3, 2]);
    }

    /// An app as the limit finds it: an old ring, and live receipts that each hold a copy of their
    /// events. One entry reads about one step of those, however many there are, so the trim
    /// starts once they are all read. A replica that lagged and installs the rows in the middle of
    /// that, or of the trim, goes on as the others do.
    #[test]
    fn old_receipts_are_read_a_step_at_a_time_and_a_snapshot_carries_the_trim() {
        let mut r = Rig::new();
        let mut lagging = [Rig::new(), Rig::new()];
        for r in lagging.iter_mut().chain([&mut r]) {
            let _i = r.apply(1, &init(0));
        }
        for index in 2..=9 {
            let key = format!("node:c-{index}");
            let old = copied(&emitting(index - 1, (Some(&key), 1), &[1_000], None));
            let _a = r.apply(index, &old);
        }
        let quiet = |index: u64| emitting(index - 1, (None, 1), &[], None);
        let _s = r.apply(10, &emitting(9, (None, 1), &[], Some(3_000)));
        let mut held = Vec::new();
        for index in 11..=26 {
            let _a = r.apply(index, &quiet(index));
            held.push(ring(&r).len());
            for (replica, installs_at) in lagging.iter_mut().zip([14, 22]) {
                if index == installs_at {
                    install_into(&r, replica);
                } else if index > installs_at {
                    let _b = replica.apply(index, &quiet(index));
                    assert_eq!(state_rows(replica), state_rows(&r), "{index}");
                }
            }
        }
        // Over at entry 12: entries 12 to 19 read a receipt each, and entry 19 drops the first.
        assert_eq!(held, [8, 8, 8, 8, 8, 8, 8, 8, 7, 6, 5, 4, 3, 2, 2, 2]);
        for replica in &lagging {
            let told = [7, 8].map(|from| replica.machine.events_dropped_since(from));
            assert_eq!(told, [true, false]);
        }
    }

    /// The idempotency cap never takes a class below its floor. A burst of keyless
    /// calls (`node:` keys) past the cap (scaled to 5, floors to 2 caller / 1 node)
    /// leaves a caller's own record, inside its 24 h, to answer its retry.
    #[test]
    fn a_burst_of_node_keys_does_not_evict_a_callers_record_below_its_floor() {
        let mut r = Rig::new();
        r.machine.idem_limits = crate::idempotency::Limits {
            keep: [2, 1],
            cap: 5,
            ..crate::idempotency::Limits::default()
        };
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call_at(1, "mine", 1_000));
        for n in 0..20u64 {
            let index = n + 3;
            let _a = r.apply(
                index,
                &call_at(index - 1, &format!("node:c-{n}"), 1_000 + n),
            );
        }
        assert!(
            honoured(&r, "mine"),
            "a caller's record below its floor was evicted"
        );
        let rings = r.machine.state.component.head.idempotency;
        assert!(rings[0].next - rings[0].first >= 1 && rings[1].next - rings[1].first >= 1);
    }

    /// A record expires against the earlier of the newest applied entry's
    /// timestamp and the applying entry's own, so one entry stamped 25 h ahead by a
    /// skewed leader can't expire what is written after it.
    #[test]
    fn one_skewed_entry_does_not_expire_the_records_written_after_it() {
        const MIN: u64 = 60 * 1000;
        const HOUR: u64 = 60 * MIN;
        let mut r = Rig::new();
        r.machine.idem_limits.keep = [0, 0];
        let t0 = 1_000_000;
        let _i = r.apply(1, &init(0));
        // The skewed entry carries no key: nothing of its own sits in the rings.
        let _a = r.apply(2, &with_ts(&call(1, None, Vec::new()), t0 + 25 * HOUR));
        let _a = r.apply(3, &call_at(2, "after", t0 + MIN));
        let _a = r.apply(4, &call_at(3, "later", t0 + 2 * MIN));
        let _a = r.apply(5, &call_at(4, "x", t0 + 3 * MIN));
        assert!(
            honoured(&r, "after"),
            "a record written after the skew expired"
        );
        assert!(honoured(&r, "later"));
    }

    /// A key's class is decided by its prefix. A caller's own key that
    /// merely contains `node:` (`sync-node:42`) keeps its 24 hours.
    #[test]
    fn a_callers_key_containing_node_is_kept_24_hours() {
        const MIN: u64 = 60 * 1000;
        let mut r = Rig::new();
        r.machine.idem_limits.keep = [0, 0];
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call_at(1, "sync-node:42", 1_000));
        let _a = r.apply(3, &call_at(2, "x", 1_000 + 11 * MIN));
        assert!(
            honoured(&r, "sync-node:42"),
            "a caller's key got the node class"
        );
    }

    /// Retention is a function of the applied entries alone: two replicas fed the
    /// same entries keep the same records (no node clock is read).
    #[test]
    fn replicas_drop_the_same_records() {
        const MIN: u64 = 60 * 1000;
        let feed = |r: &mut Rig| {
            r.machine.idem_limits = crate::idempotency::Limits {
                keep: [0, 0],
                cap: 4,
                ..crate::idempotency::Limits::default()
            };
            let _i = r.apply(1, &init(0));
            let keys = ["a", "node:b", "c", "node:d", "e", "f"];
            for (n, key) in keys.iter().enumerate() {
                let index = n as u64 + 2;
                let _a = r.apply(index, &call_at(index - 1, key, 1_000 + n as u64 * 4 * MIN));
            }
            keys.iter()
                .map(|k| (*k, honoured(r, k)))
                .collect::<Vec<_>>()
        };
        let (mut one, mut two) = (Rig::new(), Rig::new());
        let a = feed(&mut one);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b = feed(&mut two);
        assert_eq!(a, b);
        assert_eq!(
            one.machine.state.component.head.idempotency,
            two.machine.state.component.head.idempotency
        );
        assert!(a.iter().any(|(_, kept)| !kept), "nothing expired: {a:?}");
    }

    #[test]
    fn the_storage_and_host_records_come_back_from_disk() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        let _a = r.apply(2, &call(1, Some("k"), vec![w("a", "1"), w("b", "2")]));
        let _t = r.apply(3, &tick(2, 5000, Status::Ok, Vec::new()));
        // A replica that starts again (or installed a snapshot) reads its rows.
        let mut fresh = AppMachine::new("app".into());
        calimero_log::Machine::attach(&mut fresh, r.engine.group_state(5));
        calimero_log::Machine::restore(&mut fresh, &[]).unwrap();
        assert_eq!(
            fresh.state.executor,
            Some(crate::types::Executor::Component)
        );
        assert_eq!(fresh.state.component.head, r.machine.state.component.head);
        assert_eq!(fresh.state.component.kv, r.machine.state.component.kv);
        assert!(fresh
            .component_replay(
                &Caller::Account {
                    account: "a".into()
                },
                "k"
            )
            .is_some());
    }

    /// An entry with `usage` and `ts_ms` set on its outcome.
    fn with_usage(cmd: &[u8], ts_ms: u64, usage: RunUsage) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(cmd).unwrap();
        match &mut cmd {
            ComponentCmd::Init {
                outcome, ts_ms: t, ..
            } => {
                outcome.usage = usage;
                *t = ts_ms;
            }
            ComponentCmd::Call(c) => {
                c.outcome.usage = usage;
                c.ts_ms = ts_ms;
            }
            ComponentCmd::Tick(c) => {
                c.outcome.usage = usage;
                c.ts_ms = ts_ms;
            }
            other => panic!("not a run's entry: {other:?}"),
        }
        encode_entry(&cmd)
    }

    fn cost(fuel: u64, wall_ms: u64) -> RunUsage {
        RunUsage {
            fuel,
            wall_ms,
            writes: 2,
            bytes_written: 10,
            events: 1,
            call_units: 4,
        }
    }

    #[test]
    fn utc_dates_are_proleptic_gregorian() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(59), "1970-03-01");
        assert_eq!(utc_date(11_016), "2000-02-29");
        assert_eq!(utc_date(utc_day(1_798_675_200_000)), "2026-12-31");
        assert_eq!(utc_day(DAY_MS - 1), 0);
        assert_eq!(utc_day(DAY_MS), 1);
    }

    /// Init, calls and ticks count on the UTC day of their entry; a conflicted
    /// entry counts nothing; the book keeps [`USAGE_DAYS`] days; two replicas fed the
    /// same entries hold the same book, measured or not.
    #[test]
    fn the_usage_book_sums_what_the_entries_carry() {
        let day0 = 20_000 * DAY_MS;
        let feed = |r: &mut Rig| {
            let _i = r.apply(1, &with_usage(&init(0), day0 + 5, cost(100, 3)));
            let _a = r.apply(2, &with_usage(&call(1, None, vec![]), day0 + 6, cost(7, 1)));
            let _t = r.apply(
                3,
                &with_usage(
                    &tick(2, 1000, Status::AppError, vec![]),
                    day0 + 7,
                    cost(5, 9),
                ),
            );
            // Built on a stale state: applies as nothing, counts nothing.
            let c = r.apply(
                4,
                &with_usage(&call(1, None, vec![]), day0 + 8, cost(1_000, 1)),
            );
            assert!(c.conflict);
            let _n = r.apply(
                5,
                &with_usage(&call(4, None, vec![]), day0 + DAY_MS, cost(11, 1)),
            );
        };
        let (mut one, mut two) = (Rig::new(), Rig::new());
        feed(&mut one);
        std::thread::sleep(std::time::Duration::from_millis(20));
        feed(&mut two);
        let head = &one.machine.state.component.head;
        assert_eq!(head.usage, two.machine.state.component.head.usage);
        let first = head.usage.on(utc_day(day0));
        assert_eq!(
            first,
            DayUsage {
                runs: 3,
                fuel: 112,
                wall_ms: 13,
                writes: 6,
                bytes_written: 30,
                events: 3,
                call_units: 12,
            }
        );
        assert_eq!(head.usage.on(utc_day(day0) + 1).fuel, 11);

        // 31 days on, the first day is let go and the day after it stays. The first
        // entry after a gap prunes back from the day after the newest one it found
        // (a far-future stamp can't erase real days); the next one finishes.
        for (index, ts) in [(6, 0), (7, 1)] {
            let _l = one.apply(
                index,
                &with_usage(
                    &call(index - 1, None, vec![]),
                    day0 + USAGE_DAYS * DAY_MS + ts,
                    cost(1, 1),
                ),
            );
        }
        let head = &one.machine.state.component.head;
        assert_eq!(head.usage.on(utc_day(day0)), DayUsage::default());
        assert_eq!(head.usage.on(utc_day(day0) + 1).fuel, 11);
        assert_eq!(head.usage.len(), 2);

        // A replica that starts again reads the same book.
        let mut fresh = AppMachine::new("app".into());
        calimero_log::Machine::attach(&mut fresh, one.engine.group_state(5));
        calimero_log::Machine::restore(&mut fresh, &[]).unwrap();
        assert_eq!(fresh.state.component.head.usage, head.usage);
    }

    /// One entry stamped far in the future (a leader with a wrong app-time offset)
    /// does not erase the real days: pruning never reaches further back than the
    /// window before the day the book had already reached.
    #[test]
    fn a_far_future_entry_does_not_erase_the_real_days() {
        let mut r = Rig::new();
        let day0 = 20_000 * DAY_MS;
        let _i = r.apply(1, &with_usage(&init(0), day0, cost(1, 1)));
        let _a = r.apply(
            2,
            &with_usage(&call(1, None, vec![]), day0 + DAY_MS, cost(2, 1)),
        );
        let far = day0 + 10_000 * DAY_MS;
        let _f = r.apply(3, &with_usage(&call(2, None, vec![]), far, cost(5, 1)));
        // The clock is fixed: entries are stamped on the real day again.
        let _b = r.apply(
            4,
            &with_usage(&call(3, None, vec![]), day0 + DAY_MS + 7, cost(3, 1)),
        );
        let head = &r.machine.state.component.head;
        assert_eq!(head.usage.on(utc_day(day0)).fuel, 1, "{:?}", head.usage);
        assert_eq!(head.usage.on(utc_day(day0) + 1).fuel, 5, "{:?}", head.usage);
        assert_eq!(head.usage.on(utc_day(far)).fuel, 5, "{:?}", head.usage);
    }

    #[test]
    fn an_entry_written_before_usage_counts_a_run_of_nothing() {
        let mut r = Rig::new();
        let mut old = entry_value(&init(0));
        let _gone = old["args"]["outcome"]
            .as_object_mut()
            .unwrap()
            .remove("usage");
        assert!(!r.apply(1, &raw_entry(&old)).conflict);
        let day = r.machine.state.component.head.usage.on(utc_day(1));
        assert_eq!(
            day,
            DayUsage {
                runs: 1,
                ..DayUsage::default()
            }
        );
    }

    /// An entry with no units (one its leader logged below `Feature::CallUnits`) leaves the
    /// book's row as an older release writes it, however much the run used.
    #[test]
    fn a_book_without_call_units_is_stored_as_before_them() {
        let mut r = Rig::new();
        let before = RunUsage {
            call_units: 0,
            ..cost(50_000_000, 1)
        };
        let _i = r.apply(1, &with_usage(&init(0), 1, before));
        let row = |r: &Rig| serde_json::to_value(&r.machine.state.component.head.usage).unwrap();
        assert_eq!(
            row(&r)["0"],
            json!({ "runs": 1, "fuel": 50_000_000, "wallMs": 1, "writes": 2,
                "bytesWritten": 10, "events": 1 })
        );
        assert!(serde_json::to_value(before).unwrap()["callUnits"].is_null());
        let _c = r.apply(2, &with_usage(&call(1, None, vec![]), 2, cost(1, 1)));
        assert_eq!(row(&r)["0"]["callUnits"], json!(4));
    }

    /// A book's units stop at the top, as its other figures do.
    #[test]
    fn a_days_call_units_do_not_wrap() {
        let mut day = DayUsage {
            call_units: u64::MAX - 1,
            ..DayUsage::default()
        };
        day.add_run(&cost(1, 1));
        assert_eq!(day.call_units, u64::MAX);
        day.add(&day.clone());
        assert_eq!(day.call_units, u64::MAX);
    }

    /// A denied entry writes no bytes, so it is priced on its fuel alone.
    #[test]
    fn a_denied_entrys_call_units_are_its_fuels() {
        let denied = |call_units| {
            let usage = RunUsage {
                bytes_written: 900_000,
                call_units,
                ..cost(25_000_000, 1)
            };
            let out = Outcome {
                usage,
                ..Outcome::default()
            };
            out.denied("entry too large").usage.call_units
        };
        assert_eq!(denied(220), 3);
        assert_eq!(denied(0), 0, "an entry logged below the feature has none");
    }

    #[test]
    fn a_denied_entry_keeps_the_runs_cost_but_commits_nothing() {
        let out = Outcome {
            usage: cost(9, 4),
            ..Outcome::default()
        };
        let denied = out.denied("entry too large");
        assert_eq!(denied.status, Status::Trap);
        assert_eq!(
            denied.usage,
            RunUsage {
                bytes_written: 0,
                events: 0,
                call_units: 1,
                ..cost(9, 4)
            }
        );
    }

    #[test]
    fn a_switch_keeps_the_restore_point_its_entry_names_until_the_next() {
        let point = |name: &str| RestorePointFile {
            node: 1,
            group: 7,
            source: crate::types::RestoreSource {
                name: name.into(),
                sha256: "s".into(),
                index: 3,
            },
        };
        let upgrade = |bundle: &str, base: u64, restore_point| {
            enc(&ComponentCmd::Upgrade {
                bundle: bundle.into(),
                compute_bundle: Some(format!("{bundle}c")),
                job_delivery: None,
                base_index: base,
                restore_point,
                ts_ms: 1000 + base,
            })
            .unwrap()
        };
        let mut rig = Rig::new();
        let switched = |rig: &Rig| rig.machine.state.component.head.switched.clone();
        let _ = rig.apply(1, &upgrade("b1", 0, Some(point("p1"))));
        assert_eq!(switched(&rig), None, "it left no code");
        let _ = rig.apply(2, &upgrade("b2", 1, Some(point("p2"))));
        let left = Switched {
            bundle: "b1".into(),
            compute_bundle: Some("b1c".into()),
            restore_point: point("p2"),
            ts_ms: 1001,
        };
        assert_eq!(switched(&rig), Some(left.clone()));
        let _ = rig.apply(3, &upgrade("b3", 1, Some(point("p3"))));
        assert_eq!(switched(&rig), Some(left), "that entry switched nothing");
        let _ = rig.apply(4, &upgrade("b4", 3, None));
        assert_eq!(rig.machine.state.bundle.as_deref(), Some("b4"));
        assert_eq!(switched(&rig), None, "an entry of an earlier release");
    }

    #[test]
    fn the_compute_component_changes_with_the_bundle_in_one_entry() {
        let upgrade = |bundle: &str, compute: Option<&str>, base: u64| {
            enc(&ComponentCmd::Upgrade {
                bundle: bundle.into(),
                compute_bundle: compute.map(str::to_owned),
                job_delivery: None,
                base_index: base,
                restore_point: None,
                ts_ms: 0,
            })
            .unwrap()
        };
        let mut rig = Rig::new();
        let init = enc(&ComponentCmd::Init {
            bundle: "b1".into(),
            compute_bundle: Some("c1".into()),
            job_delivery: None,
            base_index: 0,
            ts_ms: 1,
            id_term: 1,
            id_seq: 1,
            outcome: Box::default(),
        })
        .unwrap();
        let _ = rig.apply(1, &init);
        let pair = |rig: &Rig| {
            let s = &rig.machine.state;
            (s.bundle.clone(), s.component.head.compute_bundle.clone())
        };
        assert_eq!(pair(&rig), (Some("b1".into()), Some("c1".into())));
        let _ = rig.apply(2, &upgrade("b2", None, 1));
        assert_eq!(pair(&rig), (Some("b2".into()), None));
        let _ = rig.apply(3, &upgrade("b3", Some("c3"), 2));
        assert_eq!(pair(&rig), (Some("b3".into()), Some("c3".into())));
        // An entry logged before the field existed names no compute component.
        let old = json!({ "op": "componentUpgrade", "args": { "bundle": "b4", "base_index": 3 } });
        let _ = rig.apply(4, &raw_entry(&old));
        assert_eq!(pair(&rig), (Some("b4".into()), None));
    }

    /// An SDK 0.12 (wasmer) entry in a component app's log stops the group instead of applying to it.
    #[test]
    fn a_wasmer_entry_never_applies_to_a_component_app() {
        let mut r = Rig::new();
        let _i = r.apply(1, &init(0));
        // As merod before this release logged an SDK 0.12 app's blob removal.
        // It decodes as no component entry, so the group stops on it.
        let v1 = serde_json::to_vec(&json!({ "op": "blobForget", "id": "00" })).unwrap();
        assert!(
            r.apply_stops(2, &v1),
            "a wasmer entry applied to a component app"
        );
        assert_eq!(r.machine.state.last_index, 1);
    }

    #[test]
    fn only_a_component_init_decides_the_executor() {
        assert!(ComponentCmd::is_init(&init(0)));
        assert!(!ComponentCmd::is_init(&call(0, None, Vec::new())));
        // As merod before this release logged an SDK 0.12 app's `init`.
        let v1 = serde_json::to_vec(&json!({
            "op": "init", "bundle": "b", "baseIndex": 0, "outcome": { "status": "ok" },
        }))
        .unwrap();
        assert!(!ComponentCmd::is_init(&v1));
    }

    /// A call by `a` at `base` whose run sent `xcalls` and started `actions`.
    fn sending(base: u64, xcalls: Vec<XcallOut>, actions: Vec<ActionOut>) -> Vec<u8> {
        let mut cmd: ComponentCmd = decode_entry(&call(base, None, vec![])).unwrap();
        if let ComponentCmd::Call(c) = &mut cmd {
            c.outcome.xcalls = xcalls;
            c.outcome.actions = actions;
        }
        encode_entry(&cmd)
    }

    fn host_cmd(cmd: &ComponentCmd) -> Vec<u8> {
        encode_entry(cmd)
    }

    /// What a replica holds after `cmds` (`init` first, at index 1): its answers, host
    /// records, dead letters, pending actions, events, and the answer remembered under
    /// the system's key `k`.
    fn replica_after(cmds: &[Vec<u8>], batched: bool) -> Value {
        let mut r = Rig::new();
        let answers: Vec<Applied> = if batched {
            r.apply_batch(1, cmds)
        } else {
            cmds.iter()
                .zip(1..)
                .map(|(cmd, index)| r.apply(index, cmd))
                .collect()
        };
        let m = &r.machine;
        json!({
            "answers": answers,
            "head": m.state.component.head,
            "deadLetters": m.dead_letters(),
            "pendingActions": m.pending_actions(),
            "events": m.events_from(0),
            "remembered": m.component_replay(&Caller::System, "k"),
        })
    }

    /// A replica catching up applies many entries in one batch (a new replica of a moved
    /// app, a restarted one): each entry must read the host rows the entries before it in
    /// the batch wrote, or it ends somewhere its leader, which applied them one by one,
    /// did not.
    fn applies_alike_in_one_batch(cmds: &[Vec<u8>]) -> Value {
        let one_by_one = replica_after(cmds, false);
        let batched = replica_after(cmds, true);
        assert_eq!(
            batched, one_by_one,
            "a batch diverged from one-by-one apply"
        );
        one_by_one
    }

    /// The upgrade suite's case: an xcall to an app that does not exist, sent and
    /// dead-lettered, then the app moved to new replicas, which apply both entries in
    /// one batch. The dead letter was lost there (`XcallDone` read the outbox row from
    /// the committed state, where the batch had not put it yet).
    #[test]
    fn a_replica_catching_up_keeps_the_dead_letter_its_leader_wrote() {
        let x = XcallOut {
            refs: Vec::new(),
            app: "no-such-app".into(),
            method: "setFromApp".into(),
            args: json!({}),
            on_behalf_of: None,
            declared: None,
            budget: None,
        };
        let done = ComponentCmd::XcallDone {
            seq: 0,
            dead: Some("the target app does not exist".into()),
            ts_ms: 2,
        };
        let r =
            applies_alike_in_one_batch(&[init(0), sending(1, vec![x], vec![]), host_cmd(&done)]);
        assert_eq!(r["head"]["xcall"]["first"], json!(1), "{r}");
        let dead = r["deadLetters"].as_array().unwrap();
        assert_eq!(dead.len(), 1, "{r}");
        assert_eq!(dead[0]["app"], json!("no-such-app"));
        assert_eq!(dead[0]["method"], json!("setFromApp"));
        assert_eq!(dead[0]["reason"], json!("the target app does not exist"));
    }

    /// A replica after an outbox filled to `MAX_OUTBOX`, one more xcall, and its head
    /// delivered; the two sending entries carry `keep_queue`.
    fn past_a_full_outbox(keep_queue: bool) -> Value {
        let x = XcallOut {
            refs: Vec::new(),
            app: "b".into(),
            method: "m".into(),
            args: json!({}),
            on_behalf_of: None,
            declared: None,
            budget: None,
        };
        let full = usize::try_from(xcall::MAX_OUTBOX).unwrap();
        let send = |base, xcalls| {
            let mut cmd: ComponentCmd = decode_entry(&sending(base, xcalls, vec![])).unwrap();
            if let ComponentCmd::Call(c) = &mut cmd {
                c.outcome.keep_queue = keep_queue;
            }
            host_cmd(&cmd)
        };
        let delivered = host_cmd(&ComponentCmd::XcallDone {
            seq: 0,
            dead: None,
            ts_ms: 3,
        });
        replica_after(
            &[
                init(0),
                send(1, vec![x.clone(); full]),
                send(2, vec![x]),
                delivered,
            ],
            false,
        )
    }

    /// One xcall past a full outbox goes to the dead letters alone: the messages already
    /// queued stay queued and are still delivered, in order.
    #[test]
    fn a_full_outbox_keeps_its_queued_messages() {
        let r = past_a_full_outbox(true);
        let head = &r["head"]["xcall"];
        let dead = r["deadLetters"].as_array().unwrap();
        assert_eq!(dead.len(), 1, "{dead:?}");
        assert_eq!(dead[0]["reason"], json!("the outbox is full"));
        assert_eq!(head["first"], json!(1), "the head is delivered: {head}");
        assert_eq!(head["next"], json!(xcall::MAX_OUTBOX), "{head}");
    }

    /// An entry an earlier release logged (no `keepQueue`) replays as it applied then: the
    /// outbox skipped its queued messages, so a replica replaying it ends where the others
    /// did.
    #[test]
    fn a_full_outbox_entry_logged_before_replays_as_it_applied() {
        let r = past_a_full_outbox(false);
        let head = &r["head"]["xcall"];
        assert_eq!(r["deadLetters"].as_array().unwrap().len(), 1, "{r}");
        let past = xcall::MAX_OUTBOX + 1;
        assert_eq!(head["first"], json!(past), "{head}");
        assert_eq!(head["next"], json!(past), "{head}");
    }

    /// An action started, retried twice and failed within one batch ends as it did on
    /// its leader: two attempts counted, no longer pending, its starter told.
    #[test]
    fn a_replica_catching_up_ends_an_action_its_leader_ended() {
        let start = ActionOut {
            id: "a1".into(),
            method: "work".into(),
            args: json!({}),
        };
        let end = |failed: Option<&str>, retry: bool| {
            host_cmd(&ComponentCmd::ActionEnd {
                id: "a1".into(),
                failed: failed.map(str::to_owned),
                retry,
                ts_ms: 2,
                attempt: None,
                usage: None,
            })
        };
        let retried = applies_alike_in_one_batch(&[
            init(0),
            sending(1, vec![], vec![start.clone()]),
            end(None, true),
            end(None, true),
        ]);
        assert_eq!(
            retried["pendingActions"][0]["attempts"],
            json!(2),
            "{retried}"
        );
        let failed = applies_alike_in_one_batch(&[
            init(0),
            sending(1, vec![], vec![start]),
            end(None, true),
            end(Some("boom"), false),
        ]);
        assert_eq!(failed["pendingActions"], json!([]), "{failed}");
        let events = failed["events"].as_array().unwrap();
        assert!(
            events.iter().any(|e| e["kind"] == json!("ActionFailed")),
            "{failed}"
        );
    }

    /// The first answer under a node command's key stays when a retry under the same key
    /// lands in the same batch as the first.
    #[test]
    fn a_replica_catching_up_keeps_the_first_answer_under_a_key() {
        let r = applies_alike_in_one_batch(&[
            init(0),
            file_cmd(1, 2, Some("k")),
            file_cmd(1, 3, Some("k")),
        ]);
        assert_eq!(r["remembered"]["status"], json!("ok"), "{r}");
    }

    /// An end of action `a1`'s attempt `attempt` that cost `usage`, as a leader logs it.
    fn action_end(
        failed: Option<&str>,
        retry: bool,
        attempt: Option<u32>,
        usage: Option<RunUsage>,
    ) -> Vec<u8> {
        host_cmd(&ComponentCmd::ActionEnd {
            id: "a1".into(),
            failed: failed.map(str::to_owned),
            retry,
            ts_ms: 2,
            attempt,
            usage,
        })
    }

    fn started_action(base: u64) -> Vec<u8> {
        sending(
            base,
            vec![],
            vec![ActionOut {
                id: "a1".into(),
                method: "work".into(),
                args: json!({}),
            }],
        )
    }

    /// Day 0's usage in a replica's state, as `replica_after` gives it.
    fn day0(r: &Value) -> DayUsage {
        serde_json::from_value(r["head"]["usage"]["0"].clone()).unwrap_or_default()
    }

    /// Day 0 of a replica after only `init` and the call that started `a1`: two runs that
    /// cost nothing.
    fn before_the_action() -> DayUsage {
        let r = replica_after(&[init(0), started_action(1)], false);
        assert_eq!(
            day0(&r),
            DayUsage {
                runs: 2,
                ..DayUsage::default()
            }
        );
        day0(&r)
    }

    /// Each attempt of an action goes into the usage book once, with what its leader
    /// measured: two attempts that timed out and the one that failed with an app error, so
    /// three runs and their fuel, alike in a batch. A second leader's end of an attempt
    /// already ended (a leader change mid-attempt) applies as nothing: no run, no fuel, no
    /// extra attempt.
    #[test]
    fn each_action_attempt_goes_into_the_usage_book_once() {
        let r = applies_alike_in_one_batch(&[
            init(0),
            started_action(1),
            action_end(None, true, Some(0), Some(cost(5, 1))),
            // Another leader ran attempt 0 too and logged its end second.
            action_end(None, true, Some(0), Some(cost(1_000, 1))),
            action_end(None, true, Some(1), Some(cost(7, 2))),
            action_end(Some("boom"), false, Some(2), Some(cost(11, 3))),
            // The action ended: an end of it now changes nothing either.
            action_end(None, false, Some(2), Some(cost(1_000, 1))),
        ]);
        let answers = r["answers"].as_array().unwrap();
        assert_eq!(answers[3]["status"], json!("appError"), "{r}");
        assert_eq!(answers[3]["error"], json!("that attempt ended already"));
        assert_eq!(answers[6]["error"], json!("no such pending action"));
        assert_eq!(r["pendingActions"], json!([]), "{r}");
        assert!(r["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == json!("ActionFailed")));
        assert_eq!(
            day0(&r),
            DayUsage {
                // `init`, the call that started it, and its three attempts.
                runs: before_the_action().runs + 3,
                fuel: 5 + 7 + 11,
                wall_ms: 6,
                writes: 6,
                bytes_written: 30,
                events: 3,
                call_units: 12,
            },
            "{r}"
        );
    }

    /// An action done on its first attempt is one run; an end with no usage (its method was
    /// gone, so nothing ran) and an end an earlier release logged (no attempt, no usage)
    /// count nothing, and the earlier release's end still applies as it did.
    #[test]
    fn an_action_end_without_usage_counts_nothing() {
        let done = replica_after(
            &[
                init(0),
                started_action(1),
                action_end(None, false, Some(0), Some(cost(9, 4))),
            ],
            false,
        );
        assert_eq!(day0(&done).runs, before_the_action().runs + 1, "{done}");
        assert_eq!(day0(&done).fuel, 9, "{done}");
        let removed = replica_after(
            &[
                init(0),
                started_action(1),
                action_end(Some("method removed"), false, Some(0), None),
            ],
            false,
        );
        assert_eq!(removed["pendingActions"], json!([]), "{removed}");
        assert_eq!(day0(&removed), before_the_action(), "{removed}");
        let earlier = replica_after(
            &[
                init(0),
                started_action(1),
                action_end(None, true, None, None),
                action_end(None, true, None, None),
            ],
            false,
        );
        assert_eq!(earlier["pendingActions"][0]["attempts"], json!(2));
        assert_eq!(day0(&earlier), before_the_action(), "{earlier}");
    }

    /// A call or tick that timed out goes into the book as one run, with the fuel it burned up
    /// to its deadline, whatever else the app holds; it writes nothing the app sees, and two
    /// replicas fed the same entries hold the same book.
    #[test]
    fn a_timed_out_run_goes_into_the_usage_book() {
        let timed_out = |fuel| {
            host_cmd(&ComponentCmd::UnloggedRun {
                ts_ms: 3,
                usage: RunUsage {
                    fuel,
                    wall_ms: 2_000,
                    writes: 1,
                    bytes_written: 0,
                    events: 0,
                    call_units: 5,
                },
            })
        };
        let cmds = [init(0), timed_out(40), timed_out(60)];
        let r = applies_alike_in_one_batch(&cmds);
        assert_eq!(
            day0(&r),
            DayUsage {
                // `init` and the two that timed out.
                runs: 3,
                fuel: 100,
                wall_ms: 4_000,
                writes: 2,
                bytes_written: 0,
                events: 0,
                call_units: 10,
            },
            "{r}"
        );
        assert!(r["answers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["status"] == json!("ok")));
        // Negative control: without them, the book holds `init` alone.
        let none = replica_after(&cmds[..1], false);
        assert_eq!(
            day0(&none),
            DayUsage {
                runs: 1,
                ..DayUsage::default()
            },
            "{none}"
        );
        // The app's own keys are untouched: a call's diff is the only way in.
        let mut rig = Rig::new();
        for (cmd, index) in cmds.iter().zip(1..) {
            let _a = rig.apply(index, cmd);
        }
        assert!(rig.machine.state.component.kv.is_empty());
        assert_eq!(rig.machine.state.component.head.last_ts_ms, 3);
    }

    /// Watched views hear of every applied entry, once: a write by its keys, one that wrote
    /// nothing still moves the clock and index a view reads, and an upgrade changes the code
    /// every view runs.
    #[test]
    fn every_applied_entry_reaches_watched_views_once() {
        let mut r = Rig::new();
        let mut rx = r.machine.changes_tx.subscribe();
        let _ = r.apply(1, &init(0));
        while rx.try_recv().is_ok() {}

        let _ = r.apply(2, &file_call(1, 50, Status::Ok, Vec::new(), Vec::new()));
        let c = rx.try_recv().expect("an entry that wrote nothing");
        assert_eq!(c.index, 2);
        assert_eq!(c.keys.as_deref(), Some(&[][..]));

        let _ = r.apply(
            3,
            &file_call(2, 60, Status::Ok, Vec::new(), vec![w("k", "v")]),
        );
        let c = rx.try_recv().expect("a write");
        assert_eq!(c.index, 3);
        assert_eq!(c.keys.as_deref(), Some(&[b"k".to_vec()][..]));
        assert!(rx.try_recv().is_err(), "one change per entry");

        let upgrade = encode_entry(&ComponentCmd::Upgrade {
            bundle: "b2".into(),
            compute_bundle: None,
            job_delivery: None,
            base_index: 3,
            restore_point: None,
            ts_ms: 0,
        });
        let _ = r.apply(4, &upgrade);
        let c = rx.try_recv().expect("an upgrade");
        assert_eq!(c.index, 4);
        assert!(c.keys.is_none());
    }
}
