//! What goes into an invocation and what comes out of it.

use std::fmt;
use std::time::Duration;

use thiserror::Error;

use crate::abi::ComputeCaps;
use crate::files::NewFile;
use crate::runs::StartedRun;

/// Fuel per call or view, meant to run out well before [`CALL_WALL_CLOCK`] on a normally
/// loaded node, so a runaway loop ends `OutOfFuel` rather than `Timeout`.
pub const DEFAULT_FUEL: u64 = 200_000_000;
/// Memory per instance: 1,024 WASM pages (64 MiB).
pub const DEFAULT_MEMORY_PAGES: u32 = 1_024;
/// 64 KiB wasm pages in a MiB.
const PAGES_PER_MIB: u32 = 16;
/// Epoch deadline for a call or a view.
pub const CALL_WALL_CLOCK: Duration = Duration::from_secs(2);
/// The detail of a run that used its whole wall-clock budget, in its own code or waiting
/// in a host call (`HostCore::with_deadline`).
pub const WALL_CLOCK_EXCEEDED: &str = "wall clock exceeded";

/// Which entry point of `handle` runs, mirroring the WIT `invocation-kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvocationKind {
    Call,
    View,
    Action,
    Timer,
    XcallDeliver,
    Init,
    Migrate,
}

/// Who invoked the method. Mirrors the WIT `caller` variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    Account(String),
    ApiKey {
        key_id: String,
        account: String,
    },
    Public,
    System,
    App(String),
    /// An anonymous visitor through one of the instance's public links: the link (its key)
    /// and the visitor's Ed25519 public key (hex). The WIT `caller` names it `public`, and
    /// `context.visitor` (0.5.6) names the link and key.
    Visitor {
        link: String,
        key: String,
    },
}

impl Caller {
    /// The account a person's or an API key's call acts for; none for any other caller.
    #[must_use]
    pub fn account(&self) -> Option<&str> {
        match self {
            Self::Account(account) | Self::ApiKey { account, .. } => Some(account),
            Self::Public | Self::System | Self::App(_) | Self::Visitor { .. } => None,
        }
    }
}

/// A timer tick's slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerCtx {
    pub scheduled_ms: u64,
    pub previous_ms: Option<u64>,
}

/// The run a compute invocation belongs to: its id, the app's owner as fixed at the start,
/// and the files it may read. A run sees nothing else of the app's context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputeCtx {
    pub run_id: String,
    pub owner: String,
    pub inputs: Vec<String>,
}

/// One invocation of an app method.
///
/// `id_term` is the leader's Raft term while it runs the invocation and `id_seq` the
/// leader's per-term execution counter, assigned by the executor, incremented for every
/// execution (re-runs included) and never repeated within a term; together they make
/// `unique_id` unique without knowing the log index, which is assigned only at proposal.
/// `entry_ts_ms` is the entry timestamp for calls, timers, init, migrate and xcall
/// delivery, and the timestamp of the applied entry being read for views. `seed` is the
/// leader's fresh seed for the run; views and actions ignore it and draw from the node's
/// CSPRNG. A compute run is an action that
/// carries `compute`: it draws from `seed` and sees `entry_ts_ms`, like a logged run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub kind: InvocationKind,
    pub method: String,
    pub args: Vec<u8>,
    pub caller: Caller,
    pub entry_ts_ms: u64,
    pub id_term: u64,
    pub id_seq: u64,
    pub seed: [u8; 32],
    pub timer: Option<TimerCtx>,
    pub compute: Option<ComputeCtx>,
}

/// Per-invocation limits the engine enforces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub wall_clock: Duration,
    pub memory_pages: u32,
    pub fuel: u64,
}

impl Budget {
    /// The budget of a call, timer, init or xcall delivery.
    #[must_use]
    pub const fn call() -> Self {
        Self {
            wall_clock: CALL_WALL_CLOCK,
            memory_pages: DEFAULT_MEMORY_PAGES,
            fuel: DEFAULT_FUEL,
        }
    }

    /// The budget of an action run: the wall clock it declares; fuel and memory as a call.
    #[must_use]
    pub const fn action(wall_secs: u32) -> Self {
        Self {
            wall_clock: Duration::from_secs(wall_secs as u64),
            ..Self::call()
        }
    }

    /// The budget a compute method declares.
    #[must_use]
    pub fn compute(caps: &ComputeCaps) -> Self {
        Self {
            wall_clock: Duration::from_secs(caps.wall_secs.into()),
            memory_pages: caps.memory_mib.saturating_mul(PAGES_PER_MIB),
            fuel: caps.fuel,
        }
    }

    /// The budget of a view; the same limits as a call.
    #[must_use]
    pub const fn view() -> Self {
        Self::call()
    }
}

/// Why an invocation trapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrapKind {
    OutOfFuel,
    /// The wall-clock budget ran out.
    Timeout,
    /// A compute run's interrupt flag was set.
    Cancelled,
    /// The node could not serve the run (no instance slot, allocation or file bytes): never the
    /// app's fault, retryable.
    Unavailable,
    OutOfMemory,
    StackOverflow,
    Fault,
    HostDenied,
}

/// How an invocation ended. Anything but `Ok` drops the diff and the events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    AppError { code: String, message: String },
    Trap { kind: TrapKind, detail: String },
}

/// One state change; `key` is the stored key, generation prefix included.
/// `value: None` deletes the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

/// Who receives an event. Mirrors the WIT `audience` variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Audience {
    All,
    Caller,
    Accounts(Vec<String>),
    Team(String),
    OrgMembers(String),
    OrgAdmins(String),
}

/// An event emitted by a method; delivered only if the invocation ends `Ok`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub name: String,
    pub data: Vec<u8>,
    pub audience: Audience,
}

/// A message to another app's method: kept in the run's outbox and delivered
/// by the platform after the entry commits, only if the run ends `Ok`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xcall {
    pub app: String,
    pub method: String,
    pub args: Vec<u8>,
    /// Byte refs of the app the target receives as its own (`xcall.send-with-bytes`), each one
    /// the app holds; empty for `xcall.send`.
    pub refs: Vec<String>,
}

/// What an invocation cost. `writes` is counted by the host core; `peak_memory` is the most
/// linear memory the engine granted, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub fuel: u64,
    pub cpu: Duration,
    pub writes: u32,
    pub peak_memory: u64,
}

/// Everything the executor sees of an invocation. Its `Debug` counts the log lines and never
/// prints them: they are the app's own output and may hold user data.
#[derive(Clone, PartialEq, Eq)]
pub struct Outcome {
    pub status: Status,
    pub result: Vec<u8>,
    pub diff: Vec<Write>,
    pub events: Vec<Event>,
    /// The xcalls the run sent; empty unless `Ok`.
    pub xcalls: Vec<Xcall>,
    /// The actions the run started; empty unless `Ok`.
    pub actions: Vec<crate::action::ActionStart>,
    /// The app's own log lines (stdout, stderr, `log`), whatever the status. They may hold
    /// user data: the node keeps none of them, in a log entry or on a job node.
    pub logs: Vec<String>,
    /// A logged run's outbound requests and their responses, for its log entry;
    /// kept whatever the status, since they left the node. Empty for views and actions.
    pub http: Vec<crate::action::HttpExchange>,
    /// Files the run finished; empty unless the status is `Ok`.
    pub new_files: Vec<NewFile>,
    /// The files among `new_files` made by `files.join`, and the files each consumed; empty
    /// unless the status is `Ok`.
    pub joined: Vec<crate::files::Joined>,
    /// The parts a view answered as a stream; empty unless the status is `Ok`.
    pub stream: Vec<crate::files::StreamPart>,
    /// The runs the run started and the active ones it asked to cancel; empty unless the status
    /// is `Ok`.
    pub compute_starts: Vec<StartedRun>,
    pub compute_cancels: Vec<String>,
    /// The jobs the run submitted; empty unless the status is `Ok`.
    pub job_changes: Vec<crate::jobs::JobChange>,
    pub usage: Usage,
    /// What the run read, when it was asked to record it (`HostCore::with_read_set`).
    pub read_set: Option<crate::read_set::ReadSet>,
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outcome")
            .field("status", &self.status)
            .field("result", &self.result)
            .field("diff", &self.diff)
            .field("events", &self.events)
            .field("xcalls", &self.xcalls)
            .field("actions", &self.actions)
            .field("logs", &self.logs.len())
            .field("http", &self.http)
            .field("new_files", &self.new_files)
            .field("joined", &self.joined)
            .field("stream", &self.stream)
            .field("compute_starts", &self.compute_starts)
            .field("compute_cancels", &self.compute_cancels)
            .field("job_changes", &self.job_changes)
            .field("usage", &self.usage)
            .finish()
    }
}

/// A role in an org, ordered from least to most privileged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OrgRole {
    Guest,
    Member,
    Admin,
    Owner,
}

/// Identity facts the host core asks the node about; the node's replica answers.
pub trait Directory: Send + Sync {
    /// The org the app is installed in, if any.
    fn org(&self) -> Option<String>;
    /// The account that owns the app.
    fn app_owner(&self) -> String;
    /// The account's role in the app's org.
    fn org_role(&self, account: &str) -> Option<OrgRole>;
    /// Whether the account belongs to the team.
    fn in_team(&self, account: &str, team: &str) -> bool;
    /// Whether the team exists, for checking event audiences.
    fn team_exists(&self, team: &str) -> bool;
    /// The account's membership in the app's own org, with its role: at most that one
    /// org, and nothing for a personal app.
    fn orgs_of(&self, account: &str) -> Vec<(String, OrgRole)>;
    /// The app linked under `name` (a reference of the app's release: a unit member or an
    /// attached app). None by default.
    fn linked(&self, _name: &str) -> Option<String> {
        None
    }
    /// The app whose unit this one is a member of: the instance whose release created it
    /// (`uses` with `mode: create`). None by default.
    fn unit_of(&self) -> Option<String> {
        None
    }
    /// The scope (JSON text) of `account`'s grant on the app: what its managers set on the
    /// person's grant for the app to read. None by default.
    fn grant_scope(&self, _account: &str) -> Option<String> {
        None
    }
    /// The release `package@version` a job `submitter` (an account) submits may pin, or why not
    /// (`MODULE_NOT_ALLOWED`, `MODULE_UNAVAILABLE`). None installed by default.
    fn job_module(
        &self,
        _submitter: Option<&str>,
        _package: &str,
        _version: &str,
    ) -> Result<crate::JobModule, &'static str> {
        Err(crate::MODULE_UNAVAILABLE)
    }
}

/// A host call the policy refuses. The engine turns it into `Trap(HostDenied)`.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("host denied: {0}")]
pub struct HostDenied(pub String);

impl HostDenied {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

/// An invocation `HostCore::new` refuses.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum InvalidInvocation {
    /// A `Timer` invocation without its `TimerCtx`.
    #[error("a timer invocation needs its timer slot")]
    TimerWithoutSlot,
    /// A `TimerCtx` on an invocation that is not a timer tick.
    #[error("only a timer invocation carries a timer slot")]
    SlotOutsideTimer,
    /// A compute run on an invocation that is not an action.
    #[error("only an action invocation carries a compute run")]
    RunOutsideAction,
    /// A `via` on a run another app did not deliver, or whose caller is not a person.
    #[error("only a person's call another app delivered carries the app it came through")]
    ViaOutsideXcall,
    /// An inbound request on a run that is not a public call or view.
    #[error("only a public call or view carries an inbound request")]
    InboundOutsideRoute,
}

/// A request an inbound route took, as the node hands it to the route's handler
/// (`context.inbound`; [Inbound routes](https://calimero-network.github.io/core/protocol/inbound/)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboundRequest {
    /// The route's name in the release's manifest.
    pub route: String,
    /// The HTTP method, uppercase.
    pub method: String,
    /// What follows `/{app}/{route}`, empty or starting with `/`.
    pub path: String,
    /// The raw query, without `?`.
    pub query: String,
    /// The headers the route lists that the request carried, lowercase names.
    pub headers: Vec<(String, String)>,
    /// The raw body, exactly as sent; empty for the secret method's run.
    pub body: Vec<u8>,
    /// The scheme the node checked the signature with; none for a route without one.
    pub verified: Option<String>,
}

#[cfg(test)]
mod tests;
