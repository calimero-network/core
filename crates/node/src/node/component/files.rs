//! The files of a component app on the node: the provider a run reads and writes them through,
//! and their bytes on the app's replicas (pushed before the entry that marks them is proposed).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use calimero_app_host::{
    parse_blob_id, FileError, FileInfo, FileRead, FileWrite, Files, InvocationKind, NewFile,
    NewSegment, ReadError, FILE_CORRUPT, FILE_FAILED, JOIN_BAD_PART, JOIN_NO_PARTS, NO_SUCH_FILE,
};
use calimero_log::NodeId;
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use ring::digest::{Context, SHA256};
use serde_json::{json, Value};
use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tracing::warn;

use crate::app::AppMachine;
use crate::component::blobs::{BlobRecord, Blobs, FileSeal};
use crate::component::{parse_hex32, CallBody, ComponentCmd, FileMark};
use crate::error::ApiError;
use crate::files::{file_id, Segment, SegmentReader, SegmentWriter, SEGMENT_BYTES};
use crate::node::{off_workers, Node, FORWARD_TIMEOUT};
use crate::system::SystemCmd;

/// The longest a run waits to fetch a file it does not hold from the app's replicas.
const FETCH_WAIT: Duration = Duration::from_secs(5);
/// The longest a call waits for its files to be taken: inside one forward, so the client's
/// idempotency key makes a retry safe.
pub(super) const PUSH_WAIT: Duration = Duration::from_secs(4);
/// How long a push waits in all for replicas still taking a segment that a majority holds.
const LATE_WAIT: Duration = Duration::from_secs(1);
/// The longest a push waits to learn its targets' releases, once per peer: one that never answers
/// leaves the rest of the push's wait for the others.
const RELEASE_WAIT: Duration = Duration::from_secs(2);
/// How long the next pushes of an app do not wait for a replica that was late with one.
const LATE_FOR: Duration = Duration::from_secs(5);
/// The longest a logged entry waits for its new files to be charged to the quota: charge and
/// push together stay inside one forward.
const CHARGE_WAIT: Duration = Duration::from_millis(800);
/// The longest the removal of files' bytes runs in the background.
const DELETE_WAIT: Duration = Duration::from_secs(30);
/// How long a logged run waits for the node-wide open-bytes budget before it is aborted.
const OPEN_WAIT: Duration = Duration::from_secs(1);
/// The ciphertext bytes open file readers hold across all runs of the node.
pub(in crate::node) const MAX_OPEN_FILE_BYTES: usize = 1 << 30;
/// The ciphertext bytes the readers of one run hold.
pub(in crate::node) const MAX_RUN_OPEN_BYTES: usize = 256 << 20;
/// The ciphertext bytes the new files of all runs of the node hold until their entries are proposed.
pub(in crate::node) const MAX_PENDING_FILE_BYTES: usize = 256 << 20;
/// The distinct files one run may open: each is named in the egress log.
const MAX_OPENED_FILES: usize = 1_024;
const TOO_MANY_OPENED: &str = "too many files opened in one run";
/// Bytes of the account id a peer names as a file's uploader.
const MAX_UPLOADER_BYTES: usize = 128;
/// The bytes being pushed to replicas at once, across all calls of the node.
pub(in crate::node) const MAX_PUSH_BYTES: usize = 512 << 20;
/// What an open reader holds at most: one segment, as fetched.
const OPEN_READER_BYTES: u64 = SEGMENT_BYTES as u64;
/// Segments or blobs of one push sent at once.
const MAX_PUSHING_BLOBS: usize = 2;
/// The code of a call whose files did not reach a majority of the replicas; the leader's
/// forward loop does not retry it, the client does, with its key.
pub const FILES_UNAVAILABLE: &str = "FILES_UNAVAILABLE";
/// The code of an answer that names the app's leader in `details.leaderUrl`.
pub(super) const NOT_LEADER: &str = "NOT_LEADER";

const _: () = assert!(MAX_PENDING_FILE_BYTES >= 2 * calimero_app_host::MAX_RUN_FILE_BYTES as usize);
const _: () =
    assert!(PUSH_WAIT.as_millis() + CHARGE_WAIT.as_millis() < FORWARD_TIMEOUT.as_millis());

/// The node-wide budget for the ciphertext one run's new files hold in memory: bytes are taken
/// as the guest writes and return when this drops, once the run's entry is proposed or the run
/// failed. A run that cannot get them fails and holds nothing, so runs never hold more than the
/// budget between them.
pub(super) struct PendingBytes {
    node: Arc<Semaphore>,
    held: std::sync::Mutex<Option<OwnedSemaphorePermit>>,
    #[cfg(feature = "testing")]
    low: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

impl PendingBytes {
    pub(super) fn new(node: Arc<Semaphore>) -> Self {
        Self {
            node,
            held: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            low: None,
        }
    }

    /// Gives back `bytes` of what this run took.
    fn release(&self, bytes: usize) {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(part) = held.as_mut().and_then(|total| total.split(bytes)) {
            drop(part);
        }
    }

    /// Takes `bytes` more from the node's budget, or none of them.
    fn reserve(&self, bytes: usize) -> bool {
        let Ok(bytes) = u32::try_from(bytes) else {
            return false;
        };
        let Ok(permit) = Arc::clone(&self.node).try_acquire_many_owned(bytes) else {
            return false;
        };
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match held.as_mut() {
            Some(total) => total.merge(permit),
            None => *held = Some(permit),
        }
        #[cfg(feature = "testing")]
        if let Some(low) = &self.low {
            let _was = low.fetch_min(
                self.node.available_permits(),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        true
    }
}

/// Bytes a run leaves to store: a segment of a file (named by its hex hash).
#[derive(Clone)]
pub struct Blob {
    pub id: String,
    /// `None` for a segment a writer already stored here: it is read back to be pushed.
    pub bytes: Option<axum::body::Bytes>,
}

/// What a logged entry stored and counted against the quota: undone if it does not commit.
#[derive(Default)]
pub(super) struct Stored {
    /// The hashes of the segments stored for the entry.
    pub segments: Vec<String>,
    /// Plaintext bytes charged for them.
    pub charged: u64,
    /// The call units the entry adds to the app's usage book.
    pub call_units: u64,
    /// The segments are a compute run's outputs, which another leader may have registered: deleted
    /// only once the blob records are known ([`Node::delete_unmarked_outputs`]).
    pub outputs: bool,
    /// Holds the entry's segments out of the sweep until the entry is decided.
    pub _pin: Option<crate::node::SegmentPin>,
}

/// Knobs and counters for tests (feature `testing`).
#[cfg(feature = "testing")]
pub(crate) struct Probes {
    pub peer_blobs: std::sync::Mutex<crate::node::PeerBlobs>,
    pub file_pushes: std::sync::atomic::AtomicU64,
    /// Segments read off this node's disk and hashed.
    pub segment_reads: std::sync::atomic::AtomicU64,
    pub run_kicks: std::sync::atomic::AtomicU64,
    pub blob_puts_seen: std::sync::atomic::AtomicU64,
    pub conflict_next_call: std::sync::atomic::AtomicBool,
    pub oversize_usage: std::sync::atomic::AtomicBool,
    /// How many times a leader asked an app whether a sweep is due.
    pub sweep_scans: std::sync::atomic::AtomicU64,
    /// How many runs this node made for entries it was to log.
    pub logged_runs: std::sync::atomic::AtomicU64,
    /// How many of those were attempted on the async worker.
    pub attempts: std::sync::atomic::AtomicU64,
    /// How many attempts on the applied state were cut and run again off it.
    pub attempts_cut: std::sync::atomic::AtomicU64,
    /// How many attempts built ahead of the log were.
    pub attempts_cut_ahead: std::sync::atomic::AtomicU64,
    /// How many attempts built ahead of the log finished.
    pub attempts_kept_ahead: std::sync::atomic::AtomicU64,
    /// The error of the last attempt cut.
    pub last_cut: std::sync::Mutex<serde_json::Value>,
    /// What to run once between the next cut attempt and its run in full.
    pub on_cut: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// What caps an attempt.
    pub attempt_limits: std::sync::Mutex<super::AttemptLimits>,
    /// How many times this node went to delete segments.
    pub segment_deletes: std::sync::atomic::AtomicU64,
    /// The wall time of each call run this node finished.
    pub call_runs: std::sync::Mutex<Vec<std::time::Duration>>,
    /// While set, every run final this node logs conflicts.
    pub conflict_finals: std::sync::atomic::AtomicBool,
    pub never_placed: std::sync::atomic::AtomicBool,
    /// Names a bogus source in the next call's publish marks, as a faulty leader would.
    pub forge_next_publish: std::sync::atomic::AtomicBool,
    pub run_open_cap: std::sync::atomic::AtomicUsize,
    /// How long a backup pass copies file bytes, in ms.
    pub segment_copy_ms: std::sync::atomic::AtomicU64,
    /// Fails the next mark commit: 1 before it is proposed, 2 after it applied, 3 after
    /// another upload committed under the same key.
    pub commit_fault: std::sync::atomic::AtomicU8,
    /// The waits of the leader's run driving, shortened by tests.
    pub limits: std::sync::Mutex<crate::node::ComputeLimits>,
    /// While set, a replica counts as running an older release than this node.
    pub replica_behind: std::sync::atomic::AtomicBool,
    /// While set, this node does not send the hand-over command after an app transfer.
    pub hand_over_lost: std::sync::atomic::AtomicBool,
    /// `Node::hold_confirmed`: 0 off, 1 asked for, 2 while a request waits.
    pub confirmed_held: std::sync::atomic::AtomicU8,
    /// The next read of an organization's standing answers `503`.
    pub standings_lag: std::sync::atomic::AtomicBool,
    /// While set, the upgrade runs this node drives begin no further pass (`Node::hold_runs`).
    pub runs_held: std::sync::atomic::AtomicBool,
    /// Passes after which an upgrade run went back to apps it found behind (`Node::run_passes`).
    pub run_passes: std::sync::atomic::AtomicU64,
    /// While set, this node seeds no organization's group it leads (`Node::hold_seeds`).
    pub seeds_held: std::sync::atomic::AtomicBool,
    /// The next `UpgradeApp` this node writes answers `503` once it committed.
    pub upgrade_answer_lost: std::sync::atomic::AtomicBool,
    /// Whether the next upgrade loses the answer of its app's group, which switched.
    #[cfg(feature = "testing")]
    pub switch_answer_lost: std::sync::atomic::AtomicBool,
    /// The writes `Node::write_routed` brought to their group.
    pub routed_writes: std::sync::atomic::AtomicU64,
    /// The next `UpgradeApp` this node writes is sent again once it committed.
    pub upgrade_sent_twice: std::sync::atomic::AtomicBool,
    /// While set, this node's system reads fail.
    pub system_outage: std::sync::atomic::AtomicBool,
    /// While set, this node answers `internal/read-index` `404`, as a release before the route.
    pub read_index_route_gone: std::sync::atomic::AtomicBool,
    /// While set, this node's read-index requests to other groups' leaders wait in their
    /// queues unsent (`Node::hold_leader_indexes`).
    pub leader_indexes_held: std::sync::atomic::AtomicBool,
    /// How long an upgrade run retries (`Node::retry_runs_for`), in ms; as in production at `u64::MAX`.
    pub run_retry_ms: std::sync::atomic::AtomicU64,
    /// The longest an event stream tries to judge (`Node::end_event_streams_after`).
    pub events_judged_ms: std::sync::atomic::AtomicU64,
    /// Wakes the senders [`Probes::leader_indexes_held`] holds once it is lifted.
    pub leader_indexes_go: tokio::sync::Notify,
    /// While set, the leader's delivery round waits before each job delivery.
    pub deliveries_held: std::sync::atomic::AtomicBool,
    /// Wakes the round [`Probes::deliveries_held`] holds once it is lifted.
    pub deliveries_go: tokio::sync::Notify,
    /// While set, this node refuses the system group's Raft messages, so it stops applying
    /// system entries while its app groups go on.
    pub system_log_held: std::sync::atomic::AtomicBool,
    /// The fewest bytes the pending budget had left.
    pub pending_low: Arc<std::sync::atomic::AtomicUsize>,
    /// The fewest bytes the push budget had left.
    pub push_low: std::sync::atomic::AtomicUsize,
    /// How many unpushed segments a body session may hold.
    pub upload_window: std::sync::atomic::AtomicUsize,
    /// How long an upload's `complete` waits for its segments to reach a majority.
    pub upload_complete_wait: std::sync::Mutex<Duration>,
    /// How many bytes of bodies no call kept an account may have sent in a day.
    pub unused_body_cap: std::sync::atomic::AtomicU64,
    /// How long an upload request is retried on `503` before it gives up.
    pub upload_op_wait: std::sync::Mutex<Duration>,
    /// How long creating an app waits for its `init` to commit.
    pub app_start_wait: std::sync::Mutex<Duration>,
    /// How long a replica move may hold the app's writes.
    pub move_hold_limit: std::sync::Mutex<Duration>,
    /// How long a replica move waits for a leader it removes to lead no more.
    pub move_lead_on_wait: std::sync::Mutex<Duration>,
    /// How long a replica move waits for a node that gets no further.
    pub move_join_stall: std::sync::Mutex<Duration>,
    /// The step a replica move stops at (`Node::stop_move_at`), and whether it fails there.
    pub move_stop: std::sync::Mutex<Option<(&'static str, bool)>>,
    /// The step a replica move is held at now.
    pub move_held: std::sync::Mutex<Option<&'static str>>,
    /// How long a call, a view, an app's upgrade and a replica move here try before they give up.
    pub request_wait: std::sync::Mutex<Duration>,
    /// Fails the next segment a body session stores.
    pub segment_store_fault: std::sync::atomic::AtomicBool,
    /// Fails the next barrier a failed mark commit asks for, leaving its outcome unknown.
    pub barrier_fault: std::sync::atomic::AtomicBool,
    /// Holds the next push of files on this node after they are stored, before its entry commits.
    pub push_hold: std::sync::Mutex<Option<Hold>>,
    /// Holds the next blob deletion on this node between its checks and its delete.
    pub deletion_hold: std::sync::Mutex<Option<Hold>>,
    /// Holds the next xcall whose person this node judges, once the grant was read.
    pub caller_hold: std::sync::Mutex<Option<Hold>>,
    /// Holds the next call this node runs, once it caught up and before it judges the caller.
    pub judge_hold: std::sync::Mutex<Option<Hold>>,
    /// Where a test stops the next logged call, after its last check and before its proposal.
    pub propose_hold: std::sync::Mutex<Option<Hold>>,
    /// While set, a development (mock) job node is held to the scratch rule a TDX one is.
    pub strict_job_scratch: std::sync::atomic::AtomicBool,
    /// Organizations this node reads from their tenant group's leader although it holds a
    /// copy (`Node::read_org_remotely`), as a node without one does.
    pub orgs_read_remotely: std::sync::Mutex<std::collections::BTreeSet<String>>,
}

/// A test's hold on a code path: it notifies `.0` on arrival and waits for `.1` to go on.
#[cfg(feature = "testing")]
pub type Hold = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

/// Sets a hold in `slot` for the next arrival and returns the test's ends of it.
#[cfg(feature = "testing")]
pub(crate) fn set_hold(slot: &std::sync::Mutex<Option<Hold>>) -> Hold {
    let hold: Hold = Hold::default();
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hold.clone());
    hold
}

/// Stops at a hold a test set in `slot`, once.
#[cfg(feature = "testing")]
pub(crate) async fn checkpoint(slot: &std::sync::Mutex<Option<Hold>>) {
    let hold = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some((reached, resume)) = hold {
        reached.notify_one();
        resume.notified().await;
    }
}

#[cfg(feature = "testing")]
impl Default for Probes {
    fn default() -> Self {
        Self {
            peer_blobs: std::sync::Mutex::new(crate::node::PeerBlobs::Accept),
            file_pushes: std::sync::atomic::AtomicU64::new(0),
            segment_reads: std::sync::atomic::AtomicU64::new(0),
            run_kicks: std::sync::atomic::AtomicU64::new(0),
            blob_puts_seen: std::sync::atomic::AtomicU64::new(0),
            conflict_next_call: std::sync::atomic::AtomicBool::new(false),
            oversize_usage: std::sync::atomic::AtomicBool::new(false),
            sweep_scans: std::sync::atomic::AtomicU64::new(0),
            logged_runs: std::sync::atomic::AtomicU64::new(0),
            attempts: std::sync::atomic::AtomicU64::new(0),
            attempts_cut: std::sync::atomic::AtomicU64::new(0),
            attempts_cut_ahead: std::sync::atomic::AtomicU64::new(0),
            attempts_kept_ahead: std::sync::atomic::AtomicU64::new(0),
            last_cut: std::sync::Mutex::default(),
            on_cut: std::sync::Mutex::default(),
            attempt_limits: std::sync::Mutex::default(),
            segment_deletes: std::sync::atomic::AtomicU64::new(0),
            call_runs: std::sync::Mutex::new(Vec::new()),
            conflict_finals: std::sync::atomic::AtomicBool::new(false),
            never_placed: std::sync::atomic::AtomicBool::new(false),
            forge_next_publish: std::sync::atomic::AtomicBool::new(false),
            run_open_cap: std::sync::atomic::AtomicUsize::new(MAX_RUN_OPEN_BYTES),
            segment_copy_ms: std::sync::atomic::AtomicU64::new(
                crate::node::SEGMENT_COPY_PER_PASS.as_millis() as u64,
            ),
            commit_fault: std::sync::atomic::AtomicU8::new(0),
            limits: std::sync::Mutex::new(crate::node::ComputeLimits::default()),
            replica_behind: std::sync::atomic::AtomicBool::new(false),
            hand_over_lost: std::sync::atomic::AtomicBool::new(false),
            confirmed_held: std::sync::atomic::AtomicU8::new(0),
            standings_lag: std::sync::atomic::AtomicBool::new(false),
            runs_held: std::sync::atomic::AtomicBool::new(false),
            run_passes: std::sync::atomic::AtomicU64::new(0),
            seeds_held: std::sync::atomic::AtomicBool::new(false),
            upgrade_answer_lost: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            switch_answer_lost: std::sync::atomic::AtomicBool::new(false),
            routed_writes: std::sync::atomic::AtomicU64::new(0),
            upgrade_sent_twice: std::sync::atomic::AtomicBool::new(false),
            system_outage: std::sync::atomic::AtomicBool::new(false),
            read_index_route_gone: std::sync::atomic::AtomicBool::new(false),
            leader_indexes_held: std::sync::atomic::AtomicBool::new(false),
            run_retry_ms: std::sync::atomic::AtomicU64::new(u64::MAX),
            events_judged_ms: std::sync::atomic::AtomicU64::new(u64::MAX),
            leader_indexes_go: tokio::sync::Notify::new(),
            deliveries_held: std::sync::atomic::AtomicBool::new(false),
            deliveries_go: tokio::sync::Notify::new(),
            system_log_held: std::sync::atomic::AtomicBool::new(false),
            pending_low: Arc::new(std::sync::atomic::AtomicUsize::new(MAX_PENDING_FILE_BYTES)),
            push_low: std::sync::atomic::AtomicUsize::new(MAX_PUSH_BYTES),
            upload_window: std::sync::atomic::AtomicUsize::new(super::uploads::UPLOAD_WINDOW),
            upload_complete_wait: std::sync::Mutex::new(super::uploads::COMPLETE_WAIT),
            unused_body_cap: std::sync::atomic::AtomicU64::new(
                super::uploads::MAX_UNUSED_BODY_BYTES,
            ),
            upload_op_wait: std::sync::Mutex::new(super::uploads::PART_FORWARD_TIMEOUT),
            app_start_wait: std::sync::Mutex::new(crate::api::apps::APP_START_WAIT),
            move_hold_limit: std::sync::Mutex::new(crate::api::ops::HOLD_WRITES_WITHIN),
            move_lead_on_wait: std::sync::Mutex::new(crate::api::ops::LEAD_ON_WITHIN),
            move_join_stall: std::sync::Mutex::new(crate::node::restore::JOIN_WAIT),
            move_stop: std::sync::Mutex::new(None),
            move_held: std::sync::Mutex::new(None),
            request_wait: std::sync::Mutex::new(crate::node::APP_WRITE_TIMEOUT),
            segment_store_fault: std::sync::atomic::AtomicBool::new(false),
            barrier_fault: std::sync::atomic::AtomicBool::new(false),
            push_hold: std::sync::Mutex::new(None),
            deletion_hold: std::sync::Mutex::new(None),
            caller_hold: std::sync::Mutex::new(None),
            judge_hold: std::sync::Mutex::new(None),
            propose_hold: std::sync::Mutex::new(None),
            strict_job_scratch: std::sync::atomic::AtomicBool::new(false),
            orgs_read_remotely: std::sync::Mutex::new(std::collections::BTreeSet::new()),
        }
    }
}

/// Runs `fut` to completion from a run's blocking thread. A current-thread runtime runs the
/// run in place on its only thread, where blocking would panic: refused with `None`.
fn block_on<T>(runtime: &Handle, fut: impl Future<Output = T>) -> Option<T> {
    (runtime.runtime_flavor() != RuntimeFlavor::CurrentThread).then(|| runtime.block_on(fut))
}

pub(crate) fn files_unavailable() -> ApiError {
    ApiError::new(
        503,
        FILES_UNAVAILABLE,
        "the replicas could not take the files; retry with the same key",
    )
    .with_details(json!({ "retryAfter": 1 }))
}

/// The voter sets a push counted its majorities over.
pub type VoterSets = Vec<BTreeSet<NodeId>>;

/// Voter sets a peer names; none when they cannot be read, so the files are sent again.
pub(in crate::node) fn readable_voters<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<VoterSets>, D::Error> {
    let named: Value = serde::Deserialize::deserialize(d)?;
    Ok(serde_json::from_value(named).ok())
}

/// The voters this node pushed segments to, by app and segment, until an entry lists them.
#[derive(Default)]
pub(in crate::node) struct Placed(std::sync::Mutex<HashMap<(String, String), VoterSets>>);

impl Placed {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), VoterSets>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn note(&self, app_id: &str, hash: &str, voters: VoterSets) {
        let _prev = self
            .lock()
            .insert((app_id.to_owned(), hash.to_owned()), voters);
    }

    fn on(&self, app_id: &str, hash: &str, voters: &VoterSets) -> bool {
        self.lock().get(&(app_id.to_owned(), hash.to_owned())) == Some(voters)
    }

    /// Forgets the segments `keep` does not name.
    pub(in crate::node) fn retain(&self, keep: impl Fn(&str) -> bool) {
        self.lock().retain(|(_, hash), _| keep(hash));
    }
}

/// What a node did with the segments of one push.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Answers {
    taken: usize,
    refused: usize,
    unanswered: usize,
}

/// The replicas late with a push of an app, each until when it counts as late, in one leader term.
#[derive(Default)]
struct LateInTerm {
    term: u64,
    until: BTreeMap<NodeId, Instant>,
}

/// The replicas late with a push, by app.
#[derive(Default)]
pub(in crate::node) struct LateReplicas(std::sync::Mutex<HashMap<String, LateInTerm>>);

impl LateReplicas {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, LateInTerm>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn known(&self, app_id: &str, term: u64) -> BTreeSet<NodeId> {
        let now = Instant::now();
        let all = self.lock();
        (all.get(app_id).filter(|late| late.term == term).into_iter())
            .flat_map(|late| &late.until)
            .filter(|(_, until)| **until > now)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Takes in what a push of `app_id` saw: a replica that took a segment is late no more.
    fn note(&self, app_id: &str, targets: &Targets) {
        let now = Instant::now();
        let mut all = self.lock();
        let late = all.entry(app_id.to_owned()).or_default();
        if late.term != targets.term {
            *late = LateInTerm {
                term: targets.term,
                ..LateInTerm::default()
            };
        }
        for (id, _) in targets.answers().iter().filter(|(_, a)| a.taken > 0) {
            let _was = late.until.remove(id);
        }
        (late.until).extend(targets.late().iter().map(|id| (*id, now + LATE_FOR)));
        all.retain(|_, late| {
            late.until.retain(|_, until| *until > now);
            !late.until.is_empty()
        });
    }
}

/// Where a push goes: the app group's voters and learners but this node.
#[derive(Debug, Default)]
struct Targets {
    me: NodeId,
    nodes: Vec<(NodeId, String)>,
    /// The voters, nodes with no address included, as the sets that each need a majority.
    voter_sets: Vec<BTreeSet<NodeId>>,
    /// The nodes late with a segment a majority took, asked again only when one is needed.
    late: std::sync::Mutex<BTreeSet<NodeId>>,
    /// The nodes late with an earlier push of this term: each segment starts to be sent to them, but
    /// is not waited for.
    known_late: BTreeSet<NodeId>,
    term: u64,
    /// What each node answered, for the log of a refused push.
    answers: std::sync::Mutex<BTreeMap<NodeId, Answers>>,
    /// How long the push waited past its majorities so far, and until when.
    waited: std::sync::Mutex<(Duration, Option<Instant>)>,
}

impl Targets {
    fn of(
        me: NodeId,
        voter_sets: Vec<BTreeSet<NodeId>>,
        learners: &[NodeId],
        addr: impl Fn(NodeId) -> Option<String>,
    ) -> Self {
        let members: BTreeSet<NodeId> = (voter_sets.iter().flatten())
            .chain(learners)
            .copied()
            .filter(|id| *id != me)
            .collect();
        Self {
            me,
            nodes: (members.into_iter())
                .filter_map(|id| Some((id, addr(id)?)))
                .collect(),
            voter_sets,
            late: std::sync::Mutex::default(),
            known_late: BTreeSet::new(),
            term: 0,
            answers: std::sync::Mutex::default(),
            waited: std::sync::Mutex::default(),
        }
    }

    /// Whether this node and `taken` holding a file make a majority of every voter set.
    fn is_majority(&self, taken: &BTreeSet<NodeId>) -> bool {
        !self.voter_sets.is_empty()
            && self.voter_sets.iter().all(|set| {
                let held = set
                    .iter()
                    .filter(|id| **id == self.me || taken.contains(id));
                held.count() * 2 > set.len()
            })
    }

    /// The voters this push sends nothing: no address, or not cleared to hold the app.
    fn left_out(&self) -> BTreeSet<NodeId> {
        (self.voter_sets.iter().flatten().copied())
            .filter(|id| *id != self.me && !self.nodes.iter().any(|(n, _)| n == id))
            .collect()
    }

    fn waited(&self) -> std::sync::MutexGuard<'_, (Duration, Option<Instant>)> {
        self.waited
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts a wait from `since` until now, once for segments that waited together.
    fn note_wait(&self, since: Instant) {
        let (mut waited, now) = (self.waited(), Instant::now());
        let since = waited.1.map_or(since, |until| until.max(since));
        waited.0 += now.saturating_duration_since(since);
        waited.1 = Some(now);
    }

    /// What `push` came to within `wait` of `started`, logged when it was refused.
    async fn pushed_within(
        &self,
        app_id: &str,
        wait: Duration,
        started: Instant,
        push: impl Future<Output = Result<(), ApiError>>,
    ) -> Result<(), ApiError> {
        let pushed = tokio::time::timeout_at(started + wait, push).await;
        let timed_out = pushed.is_err();
        let pushed = pushed.unwrap_or_else(|_| Err(files_unavailable()));
        if let Err(e) = &pushed {
            warn!(
                app = %app_id,
                status = e.status,
                code = %e.code,
                voters = ?self.voter_sets,
                left_out = ?self.left_out(),
                answers = ?self.answers(),
                timed_out,
                elapsed_ms = started.elapsed().as_millis() as u64,
                limit_ms = wait.as_millis() as u64,
                "the replicas did not take a file"
            );
        }
        pushed
    }

    fn answers(&self) -> std::sync::MutexGuard<'_, BTreeMap<NodeId, Answers>> {
        self.answers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn late(&self) -> std::sync::MutexGuard<'_, BTreeSet<NodeId>> {
        self.late
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Sends a segment with `put`, and answers whether a majority took it by itself. A node late
    /// with an earlier segment is asked only when the others give no majority. The rest, but for
    /// the nodes known as late, then have what is left of the push's [`LATE_WAIT`], but never the
    /// time left until `deadline`.
    async fn send<Fut>(&self, deadline: Instant, put: impl Fn(String) -> Fut) -> bool
    where
        Fut: Future<Output = bool>,
    {
        let put = |(id, addr): &(NodeId, String)| {
            let (id, taken) = (*id, put(addr.clone()));
            async move {
                self.answers().entry(id).or_default().unanswered += 1;
                let took = taken.await;
                let mut answers = self.answers();
                let of = answers.entry(id).or_default();
                of.unanswered -= 1;
                of.taken += usize::from(took);
                of.refused += usize::from(!took);
                (id, took)
            }
        };
        let (mut late, in_time): (Vec<_>, Vec<_>) = {
            let late = self.late();
            self.nodes.iter().partition(|(id, _)| late.contains(id))
        };
        let mut waiting: BTreeSet<NodeId> = in_time.iter().map(|(id, _)| *id).collect();
        let mut puts: FuturesUnordered<_> = in_time.into_iter().map(&put).collect();
        let mut taken = BTreeSet::new();
        let ask_late = Instant::now() + LATE_WAIT;
        while !self.is_majority(&taken) {
            let answer = if late.is_empty() {
                puts.next().await
            } else {
                let next = tokio::time::timeout_at(ask_late, puts.next());
                next.await.unwrap_or(None)
            };
            match answer {
                Some((id, took)) => {
                    let _asked = waiting.remove(&id);
                    if took {
                        let _was = self.late().remove(&id);
                        let _new = taken.insert(id);
                    }
                }
                None if late.is_empty() => return false,
                None => puts.extend(late.drain(..).map(&put)),
            }
        }
        waiting.retain(|id| !self.known_late.contains(id));
        let rest = async {
            while !waiting.is_empty() {
                let Some((id, _)) = puts.next().await else {
                    return;
                };
                let _asked = waiting.remove(&id);
            }
        };
        let since = Instant::now();
        let left = deadline.saturating_duration_since(since) / 2;
        let wait = LATE_WAIT.saturating_sub(self.waited().0).min(left);
        let answered = tokio::time::timeout(wait, rest).await;
        self.note_wait(since);
        if answered.is_err() {
            self.late().extend(waiting);
        }
        true
    }
}

/// The files one run sees: its app's marks, and the node's store behind them. Cheap to build:
/// keys, budgets and bytes are only touched when the run touches a file.
pub(super) struct NodeFiles {
    node: Weak<Node>,
    runtime: Option<Handle>,
    app_id: String,
    blobs: Blobs,
    node_open: Arc<Semaphore>,
    run_open: Arc<Semaphore>,
    pending: Arc<PendingBytes>,
    /// The hashes of the segments this run's writers stored here.
    made: Arc<std::sync::Mutex<Vec<String>>>,
    /// Logged runs wait a little for the node-wide budget; views do not.
    waits: bool,
    /// The call's byte body as a record not yet in the app's state, which `bytes.body` answers.
    body: Option<([u8; 32], BlobRecord)>,
    /// The refs a delivered xcall carries, as records not yet in the app's state, in the order
    /// they were sent: `bytes.received` answers their ids.
    received: Vec<([u8; 32], BlobRecord)>,
    /// Whether the app's release declares bytes egress and its owner has it on: only then does
    /// `bytes.open` hand content to a call, view or timer; none when that cannot be told.
    bytes_readable: Option<bool>,
    /// The files this run opened with `bytes.open`, each once, with its size.
    opened: Arc<std::sync::Mutex<Vec<(String, u64)>>>,
    /// The parts this run already joined.
    joined: std::sync::Mutex<BTreeSet<String>>,
}

fn pending_of(node: &Node) -> PendingBytes {
    #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
    let mut pending = PendingBytes::new(Arc::clone(&node.pending_file_bytes));
    #[cfg(feature = "testing")]
    {
        pending.low = Some(Arc::clone(&node.probes.pending_low));
    }
    pending
}

impl NodeFiles {
    pub(super) fn new(node: &Node, app_id: &str, blobs: Blobs, kind: InvocationKind) -> Self {
        Self {
            node: node.this.lock().map(|w| w.clone()).unwrap_or_default(),
            runtime: Handle::try_current().ok(),
            app_id: app_id.to_owned(),
            blobs,
            node_open: Arc::clone(&node.open_file_bytes),
            run_open: Arc::new(Semaphore::new(node.run_open_cap())),
            pending: Arc::new(pending_of(node)),
            made: Arc::default(),
            waits: !matches!(
                kind,
                InvocationKind::View | InvocationKind::Action | InvocationKind::Migrate
            ),
            body: None,
            received: Vec::new(),
            bytes_readable: Some(false),
            opened: Arc::default(),
            joined: Default::default(),
        }
    }

    /// The files the run opened so far, in the order it opened them.
    pub(super) fn opened(&self) -> Vec<(String, u64)> {
        let opened = self
            .opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        opened.clone()
    }

    /// The apps the bytes of the files the run opened were received from, each once.
    pub(super) fn opened_from(&self) -> Vec<String> {
        let from: BTreeSet<String> = (self.opened().iter())
            .filter_map(|(id, _)| self.sealed(id))
            .flat_map(|(_, seal)| seal.sources.iter().cloned())
            .collect();
        from.into_iter().collect()
    }

    pub(super) fn reading(mut self, readable: Option<bool>) -> Self {
        self.bytes_readable = readable;
        self
    }

    /// The call's byte body, readable by this run before its entry records it.
    pub(super) fn with_body(mut self, body: Option<CallBody>) -> Self {
        self.body = body.and_then(|b| {
            let (id, mut record) = BlobRecord::sealed(&b.mark, 0)?;
            record.file.uploader = Some(b.uploader);
            Some((id, record))
        });
        self
    }

    /// The refs a delivered xcall carries, readable by this run before its entry records them.
    pub(super) fn with_received(mut self, refs: &[CallBody]) -> Self {
        self.received = (refs.iter())
            .filter_map(|b| {
                let (id, mut record) = BlobRecord::sealed(&b.mark, 0)?;
                record.file.uploader = Some(b.uploader.clone());
                record.file.sources.clone_from(&b.sources);
                Some((id, record))
            })
            .collect();
        self
    }

    /// The budget the new files of this run draw on; the caller keeps it while it holds their bytes.
    pub(super) fn pending(&self) -> Arc<PendingBytes> {
        Arc::clone(&self.pending)
    }

    /// Deletes the segments this run's writers stored, but those in `kept`: a file that no entry
    /// will mark leaves no bytes here.
    pub(super) fn forget_made(&self, kept: &[Blob]) {
        let made = std::mem::take(
            &mut *self
                .made
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let Some(node) = self.node.upgrade() else {
            return;
        };
        let dropped = made
            .iter()
            .filter(|hash| !kept.iter().any(|b| b.id == **hash));
        node.delete_unheld_segments(dropped.map(String::as_str));
    }

    /// Takes `held` bytes from the run's budget and from the node's.
    fn reserve(&self, held: u32) -> Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        let run = Arc::clone(&self.run_open)
            .try_acquire_many_owned(held)
            .ok()?;
        let node = Arc::clone(&self.node_open);
        let permit = if self.waits {
            let wait = tokio::time::timeout(OPEN_WAIT, node.acquire_many_owned(held));
            block_on(self.runtime.as_ref()?, wait)?.ok()?.ok()?
        } else {
            node.try_acquire_many_owned(held).ok()?
        };
        Some((run, permit))
    }

    /// The record of `id` and its seal, if it is one of the app's sealed files; a run's log and a
    /// file held inside a run are not ones the app's code sees. A compute run reads its
    /// files through the job node's provider, never this one.
    fn sealed(&self, id: &str) -> Option<(&BlobRecord, &FileSeal)> {
        let raw = parse_blob_id(id)?;
        let pending = (self.body.iter().chain(&self.received)).find(|(b, _)| *b == raw);
        let record = self.blobs.get(&raw).or(pending.map(|(_, r)| r))?;
        Some((record, Some(&record.file).filter(|f| !f.log && f.leaves())?))
    }

    /// Records that the run opens file `id`; a run past [`MAX_OPENED_FILES`] distinct ones opens no more.
    fn note_open(&self, id: &str, size: u64) -> Result<(), FileError> {
        let id = hex::encode(parse_blob_id(id).ok_or(FileError::Unavailable)?);
        let mut opened = self
            .opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if opened.iter().any(|(seen, _)| *seen == id) {
            return Ok(());
        }
        if opened.len() >= MAX_OPENED_FILES {
            return Err(FileError::Failed(TOO_MANY_OPENED.to_owned()));
        }
        opened.push((id, size));
        Ok(())
    }

    /// Whether egress is open for every app the bytes of `id` were received from; `Unavailable`
    /// when that cannot be read here or now, which is not an answer of off.
    fn sources_open(&self, id: &str) -> Result<bool, FileError> {
        let Some((_, seal)) = self.sealed(id).filter(|(_, s)| !s.sources.is_empty()) else {
            return Ok(true);
        };
        let (Some(node), Some(runtime)) = (self.node.upgrade(), self.runtime.as_ref()) else {
            return Err(FileError::Unavailable);
        };
        match block_on(runtime, node.sources_open(&seal.sources)) {
            Some(Ok(open)) => Ok(open),
            _ => Err(FileError::Unavailable),
        }
    }

    fn source(&self) -> SegmentSource {
        SegmentSource {
            node: self.node.clone(),
            runtime: self.runtime.clone(),
            app_id: self.app_id.clone(),
        }
    }
}

/// Where a reader gets segments: this node's store, else the app's other replicas.
struct SegmentSource {
    node: Weak<Node>,
    runtime: Option<Handle>,
    app_id: String,
}

impl SegmentSource {
    fn get(&self, hash: &str) -> Option<Vec<u8>> {
        let node = self.node.upgrade()?;
        if let Some(bytes) = node.local_segment(hash) {
            return Some(bytes);
        }
        let app = node.sys(|s| s.apps.records.get(&self.app_id).cloned())?;
        let peers = node.other_replicas(&app);
        let fetch = tokio::time::timeout(FETCH_WAIT, node.segment_from(hash, &peers));
        block_on(self.runtime.as_ref()?, fetch)?.ok()?.ok()
    }
}

impl Files for NodeFiles {
    fn join(&self, parts: &[String]) -> Result<NewFile, FileError> {
        if parts.is_empty() {
            return Err(FileError::Failed(JOIN_NO_PARTS.to_owned()));
        }
        let records: Vec<&BlobRecord> = parts
            .iter()
            .map(|id| self.joinable(id))
            .collect::<Option<_>>()
            .ok_or_else(|| FileError::Failed(NO_SUCH_FILE.to_owned()))?;
        // Segments are listed as they are, so all but the file's last must be whole.
        let last = records.len() - 1;
        let whole = |(at, r): (usize, &&BlobRecord)| r.whole_part(at == last);
        if !records.iter().enumerate().all(whole) {
            return Err(FileError::Failed(JOIN_BAD_PART.to_owned()));
        }
        // A part goes into one join of a call: apply refuses a second.
        let mut joined = self.joined.lock().unwrap_or_else(|e| e.into_inner());
        if parts.iter().any(|p| joined.contains(p)) {
            return Err(FileError::Failed(NO_SUCH_FILE.to_owned()));
        }
        joined.extend(parts.iter().cloned());
        drop(joined);
        self.joined_file(&records)
    }

    fn open(&self, id: &str) -> Result<Box<dyn FileRead>, FileError> {
        let (raw, seal) = self
            .sealed(id)
            .ok_or_else(|| FileError::Failed(NO_SUCH_FILE.to_owned()))?;
        let held =
            u32::try_from(raw.size.min(OPEN_READER_BYTES)).map_err(|_| FileError::Unavailable)?;
        let permits = self.reserve(held).ok_or(FileError::Unavailable)?;
        self.note_open(id, raw.size)?;
        let source = self.source();
        Ok(Box::new(SealedReader::new(
            Box::new(move |hash| source.get(hash)),
            raw.size,
            seal,
            permits,
        )))
    }

    fn info(&self, id: &str) -> Option<FileInfo> {
        #[cfg(feature = "testing")]
        if (self.node.upgrade()).is_some_and(|n| crate::testing::files_hidden(&n.config.data_dir)) {
            return None;
        }
        let (record, seal) = self.sealed(id)?;
        Some(FileInfo {
            size: record.size,
            sha256: seal.sha256.0.clone(),
            content_type: record.mime.clone(),
        })
    }

    fn bytes_readable(&self, id: &str) -> Result<bool, FileError> {
        let open = self.bytes_readable.ok_or(FileError::Unavailable)?;
        Ok(open && self.sources_open(id)?)
    }

    fn body(&self) -> Option<String> {
        self.body.as_ref().map(|(id, _)| hex::encode(id))
    }

    fn received(&self) -> Vec<String> {
        self.received
            .iter()
            .map(|(id, _)| hex::encode(id))
            .collect()
    }

    fn may_send_to(&self, target: &str) -> Result<(), String> {
        let refused = || calimero_app_host::XCALL_BYTES_REFUSED.to_owned();
        let node = self.node.upgrade().ok_or_else(refused)?;
        node.xcall_bytes(&self.app_id, target)
            .map_err(|e| format!("{}: {}", refused(), e.message))
    }

    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Ok(Box::new(SealedWriter {
            writer: Some(SegmentWriter::new()),
            segments: Vec::new(),
            node: self.node.clone(),
            made: Arc::clone(&self.made),
            pending: Arc::clone(&self.pending),
            reserved: 0,
        }))
    }
}

impl NodeFiles {
    /// The committed file `id` a join may take: one the app holds that no run or job holds;
    /// apply judges the values that refer to it, after the call's own diff.
    fn joinable(&self, id: &str) -> Option<&BlobRecord> {
        let record = self.blobs.get(&parse_blob_id(id)?)?;
        (!record.pinned()).then_some(record)
    }

    /// Lists the segments of `parts`' records in one file, hashing the whole content once with
    /// each segment checked against its hash and each part against its own mark.
    fn joined_file(&self, records: &[&BlobRecord]) -> Result<NewFile, FileError> {
        let corrupt = || FileError::Failed(FILE_CORRUPT.to_owned());
        let held = u32::try_from(SEGMENT_BYTES).map_err(|_| FileError::Unavailable)?;
        let _permits = self.reserve(held).ok_or(FileError::Unavailable)?;
        let source = self.source();
        let mut whole = Context::new(&SHA256);
        let (mut size, mut segments) = (0u64, Vec::new());
        for record in records {
            let listed: Vec<[u8; 32]> = (record.file.segments.iter())
                .map(|s| parse_hex32(s))
                .collect::<Option<_>>()
                .ok_or_else(corrupt)?;
            let mut check = SegmentReader::new(listed.clone());
            for hash in &record.file.segments {
                let bytes = source.get(hash).ok_or(FileError::Unavailable)?;
                check.check(&bytes).map_err(|_| corrupt())?;
                whole.update(&bytes);
            }
            let sha =
                <[u8; 32]>::try_from(record.file.sha256.0.as_slice()).map_err(|_| corrupt())?;
            check
                .finish_expecting(record.size, &sha)
                .map_err(|_| corrupt())?;
            size += record.size;
            segments.extend(listed);
        }
        Ok(NewFile {
            id: hex::encode(file_id(&segments)),
            size,
            sha256: whole.finish().as_ref().to_vec(),
            segments: (segments.into_iter())
                .map(|hash| NewSegment {
                    hash,
                    bytes: Vec::new(),
                })
                .collect(),
            content_type: None,
        })
    }
}

/// Cuts what the guest writes into segments and stores each here as it completes, so a writer
/// holds at most its partial segment in memory, counted against the node's pending budget.
struct SealedWriter {
    writer: Option<SegmentWriter>,
    /// The stored segments' hashes, without bytes.
    segments: Vec<NewSegment>,
    node: Weak<Node>,
    made: Arc<std::sync::Mutex<Vec<String>>>,
    pending: Arc<PendingBytes>,
    /// Bytes of the pending budget this writer holds now.
    reserved: usize,
}

impl SealedWriter {
    fn failed() -> FileError {
        FileError::Failed(FILE_FAILED.to_owned())
    }

    /// Holds `to` bytes of the pending budget: else the run is aborted and retried, as for a file
    /// it cannot read.
    fn hold(&mut self, to: usize) -> Result<(), FileError> {
        if to > self.reserved {
            if !self.pending.reserve(to - self.reserved) {
                return Err(FileError::Unavailable);
            }
        } else {
            self.pending.release(self.reserved - to);
        }
        self.reserved = to;
        Ok(())
    }

    /// Stores a completed segment on this node and keeps its hash.
    fn store(&mut self, segment: Segment) -> Result<(), FileError> {
        let node = self.node.upgrade().ok_or(FileError::Unavailable)?;
        let hash = hex::encode(segment.hash);
        let mut made = (self.made.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        // A second put would mark the run's own segment shared, and a failed run would leave it.
        if !made.contains(&hash) {
            (node.disk().put_segment(&hash, &segment.bytes)).map_err(|_| FileError::Unavailable)?;
            made.push(hash);
        }
        drop(made);
        self.segments.push(NewSegment {
            hash: segment.hash,
            bytes: Vec::new(),
        });
        Ok(())
    }

    fn buffered(&self) -> usize {
        self.writer.as_ref().map_or(0, SegmentWriter::buffered)
    }
}

impl Drop for SealedWriter {
    fn drop(&mut self) {
        self.pending.release(self.reserved);
    }
}

impl FileWrite for SealedWriter {
    fn write(&mut self, bytes: &[u8]) -> Result<(), FileError> {
        self.hold(self.buffered() + bytes.len())?;
        let done = (self.writer.as_mut())
            .ok_or_else(Self::failed)?
            .write(bytes)
            .map_err(|_| Self::failed())?;
        for segment in done {
            self.store(segment)?;
        }
        self.hold(self.buffered())
    }

    fn finish(mut self: Box<Self>) -> Result<NewFile, FileError> {
        let writer = self.writer.take().ok_or_else(Self::failed)?;
        let done = writer.finish().map_err(|_| Self::failed())?;
        self.store(done.last)?;
        Ok(NewFile {
            id: hex::encode(done.id),
            size: done.size,
            sha256: done.sha256.to_vec(),
            segments: std::mem::take(&mut self.segments),
            content_type: None,
        })
    }
}

/// Gives a segment's bytes by its hex hash, or none when nobody can.
type FetchSegment = Box<dyn Fn(&str) -> Option<Vec<u8>> + Send>;

/// Reads a file as the guest asks, a segment at a time, each checked against its hash and the
/// whole against the mark's size and SHA-256: a failed check is [`ReadError::Corrupt`], a
/// segment nobody can give [`ReadError::Unavailable`].
struct SealedReader {
    fetch: FetchSegment,
    segments: Vec<String>,
    next: usize,
    /// `None` once the stream is proven, or when the mark is malformed.
    check: Option<Check>,
    proven: bool,
    pending: Vec<u8>,
    /// Count the file's bytes against the run's and the node's open-bytes budgets until the reader drops.
    _held: (OwnedSemaphorePermit, OwnedSemaphorePermit),
}

struct Check {
    reader: SegmentReader,
    size: u64,
    sha256: [u8; 32],
}

impl SealedReader {
    fn new(
        fetch: FetchSegment,
        size: u64,
        seal: &FileSeal,
        held: (OwnedSemaphorePermit, OwnedSemaphorePermit),
    ) -> Self {
        let hashes: Option<Vec<[u8; 32]>> = seal
            .segments
            .iter()
            .map(|s| hex::decode(s).ok()?.try_into().ok())
            .collect();
        let check = hashes
            .zip(<[u8; 32]>::try_from(seal.sha256.0.as_slice()).ok())
            .map(|(hashes, sha256)| Check {
                reader: SegmentReader::new(hashes),
                size,
                sha256,
            });
        Self {
            fetch,
            segments: seal.segments.clone(),
            next: 0,
            check,
            proven: false,
            pending: Vec::new(),
            _held: held,
        }
    }

    /// Opens the next segment into `pending`, or proves the end.
    fn advance(&mut self) -> Result<(), ReadError> {
        let check = self.check.as_mut().ok_or(ReadError::Corrupt)?;
        if let Some(hash) = self.segments.get(self.next) {
            let bytes = (self.fetch)(hash).ok_or(ReadError::Unavailable)?;
            check.reader.check(&bytes).map_err(|_| ReadError::Corrupt)?;
            self.pending = bytes;
            self.next += 1;
            return Ok(());
        }
        let check = self.check.take().ok_or(ReadError::Corrupt)?;
        check
            .reader
            .finish_expecting(check.size, &check.sha256)
            .map_err(|_| ReadError::Corrupt)?;
        self.proven = true;
        Ok(())
    }
}

impl FileRead for SealedReader {
    fn read(&mut self, max: usize) -> Result<Vec<u8>, ReadError> {
        while self.pending.is_empty() && !self.proven {
            self.advance()?;
        }
        let rest = self.pending.split_off(max.min(self.pending.len()));
        Ok(std::mem::replace(&mut self.pending, rest))
    }

    fn next_load(&self) -> u64 {
        let size = self.check.as_ref().map_or(0, |c| c.size);
        let at = (self.next as u64).saturating_mul(SEGMENT_BYTES as u64);
        if self.pending.is_empty() && self.next < self.segments.len() {
            size.saturating_sub(at).min(SEGMENT_BYTES as u64)
        } else {
            0
        }
    }
}

/// The `members` that pass `check`, asked all at once; one that has not answered by `deadline`
/// is refused.
async fn allowed_by<F, Fut>(
    members: Vec<(NodeId, String)>,
    deadline: Instant,
    check: F,
) -> HashMap<NodeId, String>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = bool>,
{
    let answers = futures_util::future::join_all(members.into_iter().map(|(id, addr)| {
        let asked = check(addr.clone());
        async move {
            let ok = tokio::time::timeout_at(deadline, asked)
                .await
                .unwrap_or(false);
            ok.then_some((id, addr))
        }
    }))
    .await;
    answers.into_iter().flatten().collect()
}

impl Node {
    /// Deletes this node's copy of the segments of `blobs`: files no entry will mark.
    pub(super) fn forget_local(&self, blobs: &[Blob]) {
        self.delete_unheld_segments(blobs.iter().map(|b| b.id.as_str()));
    }

    /// Deletes this node's copy of each of `hashes` that no file of an app hosted here lists,
    /// nothing pins, no backup waits to copy, no restore point or kept state lists and only one
    /// write stored. A file is named by its
    /// content, so another writer's segment may not be listed yet: that one is left to the sweep.
    pub(crate) fn delete_unheld_segments<'h>(&self, hashes: impl IntoIterator<Item = &'h str>) {
        let mut unheld: Vec<&str> = hashes
            .into_iter()
            .filter(|hash| !self.segment_pinned(hash) && !self.holds_segment(hash))
            .collect();
        // Asked once: while a note does not read, each time reads the backup directory.
        if unheld.is_empty() || !self.knows_all_waiting() {
            return;
        }
        unheld.retain(|hash| !self.backup_files.waits_for(hash));
        // Every run ends here, most with no file: nothing to leave the async worker for.
        if unheld.is_empty() {
            return;
        }
        let for_undo = off_workers(|| self.held_for_undo());
        unheld.retain(|hash| !for_undo.contains(*hash));
        if unheld.is_empty() {
            return;
        }
        #[cfg(feature = "testing")]
        let _n = (self.probes.segment_deletes).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.disk().delete_segments(unheld, |hash, e| {
            warn!(segment = %hash, error = %e, "file bytes not deleted");
        });
    }

    /// Whether a body session or a pending entry holds `hash` out of the sweep.
    fn segment_pinned(&self, hash: &str) -> bool {
        (self.pinned_segments.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(hash)
    }

    /// Stores a run's new files here and on the app's replicas; `503 FILES_UNAVAILABLE` unless
    /// a majority of the voters hold every one, and then what was stored is removed.
    pub(super) fn persist_files(&self, app_id: &str, blobs: &[Blob]) -> Result<(), ApiError> {
        if blobs.is_empty() {
            return Ok(());
        }
        let Ok(runtime) = Handle::try_current() else {
            return Err(files_unavailable());
        };
        off_workers(|| block_on(&runtime, self.push_files(app_id, blobs, false)))
            .unwrap_or_else(|| Err(files_unavailable()))
    }

    pub(super) async fn push_files(
        &self,
        app_id: &str,
        blobs: &[Blob],
        outputs: bool,
    ) -> Result<(), ApiError> {
        match self.push_blobs(app_id, blobs, PUSH_WAIT).await {
            Ok(()) => Ok(()),
            Err(e) => {
                // No entry registers these files, so no other run can need them.
                self.discard_bytes(app_id, stored_of_blobs(blobs), outputs);
                Err(e)
            }
        }
    }

    /// Puts `blobs` on a majority of the app group's voters within `wait`; what was stored stays.
    pub(super) async fn push_blobs(
        &self,
        app_id: &str,
        blobs: &[Blob],
        wait: Duration,
    ) -> Result<(), ApiError> {
        #[cfg(feature = "testing")]
        let _n = self
            .probes
            .file_pushes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let started = Instant::now();
        let deadline = started + wait;
        let targets = (self.push_targets(app_id).await).ok_or_else(files_unavailable)?;
        let push = async {
            for batch in blobs.chunks(MAX_PUSHING_BLOBS) {
                let pushed = futures_util::future::join_all(
                    batch.iter().map(|b| self.push_blob(b, &targets, deadline)),
                )
                .await;
                pushed.into_iter().collect::<Result<Vec<()>, ApiError>>()?;
                for b in batch {
                    self.placed.note(app_id, &b.id, targets.voter_sets.clone());
                }
            }
            Ok::<(), ApiError>(())
        };
        let pushed = targets.pushed_within(app_id, wait, started, push).await;
        self.late_replicas.note(app_id, &targets);
        #[cfg(feature = "testing")]
        if pushed.is_ok() {
            self.push_checkpoint().await;
        }
        pushed
    }

    /// Whether this node holds every segment of the files `refs` a delivery to `app` carries, those
    /// it lacked fetched once from the app's other replicas or a source's: their sender put them on
    /// the nodes its record named, which the app may have left since.
    pub(super) async fn hold_refs(&self, app: &crate::types::AppRecord, refs: &[CallBody]) -> bool {
        let lacks = |h: &&String| !self.engine.has_segment(h).unwrap_or(false);
        let missing: Vec<(&CallBody, &String)> = (refs.iter())
            .flat_map(|r| r.mark.segments.iter().map(move |h| (r, h)))
            .filter(|(_, h)| lacks(h))
            .collect();
        let fetch = async {
            for (r, hash) in missing {
                let sources = self.sys(|s| {
                    (r.sources.iter())
                        .filter_map(|id| s.apps.records.get(id).cloned())
                        .collect::<Vec<_>>()
                });
                let peers: Vec<String> = (std::iter::once(app).chain(&sources))
                    .flat_map(|a| self.other_replicas(a))
                    .collect();
                if self.segment_from(hash, &peers).await.is_err() {
                    return false;
                }
            }
            true
        };
        tokio::time::timeout(PUSH_WAIT, fetch)
            .await
            .unwrap_or(false)
    }

    /// Pushes those of `segments` that this node did not push to the voters as they are now: they
    /// changed since, or another node did. What it pushed before `wait` is over stays pushed.
    pub(super) async fn place_segments(
        &self,
        app_id: &str,
        segments: &[String],
        wait: Duration,
    ) -> Result<(), ApiError> {
        let blobs: Vec<Blob> = (segments.iter())
            .filter(|id| !self.is_placed(app_id, std::slice::from_ref(id)))
            .map(|id| Blob {
                id: id.clone(),
                bytes: None,
            })
            .collect();
        if blobs.is_empty() {
            return Ok(());
        }
        self.push_blobs(app_id, &blobs, wait).await
    }

    /// Records that `voters` took `segments`, as the node that pushed them says.
    pub(super) fn note_placed(&self, app_id: &str, segments: &[String], voters: &VoterSets) {
        for hash in segments {
            self.placed.note(app_id, hash, voters.clone());
        }
    }

    pub(super) fn is_placed(&self, app_id: &str, segments: &[String]) -> bool {
        #[cfg(feature = "testing")]
        if !segments.is_empty()
            && self
                .probes
                .never_placed
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return false;
        }
        self.hosted(app_id).is_some_and(|g| {
            let voters = g.voter_sets();
            (segments.iter()).all(|hash| self.placed.on(app_id, hash, &voters))
        })
    }

    /// Puts the segments of `marks`, files of `source`, on a majority of `target`'s replicas, from
    /// this node's store or `source`'s replicas, and answers the voter sets that took them: `503`
    /// within [`PUSH_WAIT`], else the sweep takes them.
    pub(crate) async fn push_marks_to(
        &self,
        source: &str,
        target: &str,
        marks: &[FileMark],
    ) -> Result<VoterSets, ApiError> {
        let started = Instant::now();
        let deadline = started + PUSH_WAIT;
        let me = self.config.node_id;
        let (group, replicas, source_peers) = self
            .sys(|s| {
                let t = s.apps.records.get(target)?;
                let peers: Vec<String> = (s.apps.records.get(source).map(|a| a.replicas.clone()))
                    .unwrap_or_default()
                    .iter()
                    .filter(|id| **id != me)
                    .filter_map(|id| s.fleet.nodes.get(id).map(|n| n.addr.clone()))
                    .collect();
                let replicas: Vec<(NodeId, String)> = (t.replicas.iter())
                    .filter_map(|id| s.fleet.nodes.get(id).map(|n| (*id, n.addr.clone())))
                    .collect();
                Some((t.group, replicas, peers))
            })
            .ok_or_else(files_unavailable)?;
        let voters: BTreeSet<NodeId> = replicas.iter().map(|(id, _)| *id).collect();
        let allowed = allowed_by(replicas, Instant::now() + RELEASE_WAIT, |addr| async move {
            self.may_send(&addr, group).await
        })
        .await;
        let targets = Targets::of(me, vec![voters], &[], |id| allowed.get(&id).cloned());
        let push = async {
            for mark in marks {
                for hash in &mark.segments {
                    let bytes = self.segment_from(hash, &source_peers).await?;
                    let bytes = axum::body::Bytes::from(bytes);
                    self.put_on_majority(hash, &bytes, &targets, deadline)
                        .await?;
                }
            }
            Ok::<(), ApiError>(())
        };
        targets
            .pushed_within(target, PUSH_WAIT, started, push)
            .await?;
        Ok(targets.voter_sets)
    }

    /// The app group's other voters and learners, as its own Raft membership names them, but
    /// none whose release may not hold the app's data ([`Node::may_send`]); one whose release
    /// is not learnt within [`RELEASE_WAIT`] is left out.
    async fn push_targets(&self, app_id: &str) -> Option<Targets> {
        let g = self.hosted_even_empty(app_id)?;
        let (status, voter_sets) = (g.status(), g.voter_sets());
        let group = self.sys(|s| s.apps.records.get(app_id).map(|a| a.group))?;
        let members: Vec<(NodeId, String)> = self.sys(|s| {
            (voter_sets.iter().flatten().chain(&status.learners))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter_map(|id| s.replica_node(id).map(|n| (*id, n.addr.clone())))
                .collect()
        });
        let allowed = allowed_by(members, Instant::now() + RELEASE_WAIT, |addr| async move {
            self.may_send(&addr, group).await
        })
        .await;
        let targets = Targets::of(self.config.node_id, voter_sets, &status.learners, |id| {
            allowed.get(&id).cloned()
        });
        Some(Targets {
            known_late: self.late_replicas.known(app_id, status.term),
            term: status.term,
            ..targets
        })
    }

    /// The bytes of `blob`, stored here: a segment a writer stored is read back.
    async fn stored_bytes(&self, blob: &Blob) -> Result<axum::body::Bytes, ApiError> {
        if let Some(held) = &blob.bytes {
            self.disk()
                .put_segment(&blob.id, held)
                .map_err(|e| ApiError::internal(&e.to_string()))?;
            return Ok(axum::body::Bytes::copy_from_slice(held));
        }
        let engine = Arc::clone(&self.engine);
        let id = blob.id.clone();
        let found = tokio::task::spawn_blocking(move || engine.get_segment(&id))
            .await
            .map_err(|e| ApiError::internal(&e.to_string()))?
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        found
            .map(axum::body::Bytes::from)
            .ok_or_else(files_unavailable)
    }

    /// Stores `blob` here and on `targets`. Holds the push
    /// budget for the bytes it sends, one body shared by every target.
    async fn push_blob(
        &self,
        blob: &Blob,
        targets: &Targets,
        deadline: Instant,
    ) -> Result<(), ApiError> {
        let held = blob.bytes.as_ref().map_or(SEGMENT_BYTES, |b| b.len());
        let _budget = Arc::clone(&self.push_bytes)
            .acquire_many_owned(u32::try_from(held).map_err(|_| files_unavailable())?)
            .await
            .map_err(|_| files_unavailable())?;
        #[cfg(feature = "testing")]
        let _was = self.probes.push_low.fetch_min(
            self.push_bytes.available_permits(),
            std::sync::atomic::Ordering::Relaxed,
        );
        let bytes = self.stored_bytes(blob).await?;
        self.put_on_majority(&blob.id, &bytes, targets, deadline)
            .await
    }

    /// Puts segment `id` on `targets`: `503` unless a majority takes it.
    async fn put_on_majority(
        &self,
        id: &str,
        bytes: &axum::body::Bytes,
        targets: &Targets,
        deadline: Instant,
    ) -> Result<(), ApiError> {
        let put = |addr: String| {
            let bytes = bytes.clone();
            async move { self.put_segment_on(&addr, id, bytes).await.is_ok() }
        };
        if targets.send(deadline, put).await {
            Ok(())
        } else {
            Err(files_unavailable())
        }
    }

    /// [`Self::delete_files_later`] for segments no entry registers; a compute run's outputs only
    /// after the app's blob records were read through its leader.
    fn discard_bytes(&self, app_id: &str, stored: Stored, outputs: bool) {
        if !outputs {
            self.delete_files_later(app_id, stored);
            return;
        }
        let Some(node) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let app_id = app_id.to_owned();
        self.spawn_until_stopped(async move {
            node.delete_unmarked_outputs(&app_id, stored.segments).await;
        });
    }

    /// Deletes compute-output segments no file of the app lists, judged after a leader barrier and
    /// a strong read; without the barrier they stay.
    pub(super) async fn delete_unmarked_outputs(&self, app_id: &str, segments: Vec<String>) {
        let Some(g) = self.hosted(app_id) else {
            return;
        };
        let barrier = crate::component::encode_entry(&ComponentCmd::Barrier);
        if g.write(barrier, crate::node::app_write_deadline())
            .await
            .is_err()
        {
            return;
        }
        let unmarked = g
            .read_strong(|m, _| {
                segments
                    .iter()
                    .filter(|hash| !m.holds_segment(hash))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .await;
        if let Ok(unmarked) = unmarked {
            let stored = Stored {
                segments: unmarked,
                ..Stored::default()
            };
            self.delete_files(&stored).await;
        }
    }

    /// Whether a component app hosted here lists `hash` as a segment of one of its files; true
    /// when the apps cannot be read, or one gets its copy or a newer one, so nothing is deleted on a
    /// guess.
    pub(crate) fn holds_segment(&self, hash: &str) -> bool {
        let Ok(apps) = (self.apps.read()).map(|a| a.values().cloned().collect::<Vec<_>>()) else {
            return true;
        };
        apps.iter().any(|g| {
            g.applied() == 0 || g.installing() || g.read_local(|m, _| m.holds_segment(hash))
        })
    }

    /// Removes the segments of `stored` here and on the app's other replicas, in
    /// a task of its own: nobody waits for it. A replica that misses it keeps unreachable bytes.
    pub(super) fn delete_files_later(&self, app_id: &str, stored: Stored) {
        let Some(node) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let app_id = app_id.to_owned();
        self.spawn_until_stopped(async move {
            let removal = node.delete_files(&stored);
            if tokio::time::timeout(DELETE_WAIT, removal).await.is_err() {
                warn!(app = %app_id, "file bytes not deleted everywhere in time");
            }
        });
    }

    async fn delete_files(&self, stored: &Stored) {
        // Replicas' copies of the segments go with the sweep, after its grace.
        for hash in &stored.segments {
            self.delete_segment(hash);
        }
    }

    fn delete_segment(&self, hash: &str) {
        self.delete_unheld_segments([hash]);
    }
}

impl Node {
    /// Counts `delta` plaintext bytes of files (negative: a release) against the app's payer in the
    /// system log; `429 QUOTA_EXCEEDED` when a charge would pass the quota.
    pub(crate) async fn count_file_bytes(&self, app_id: &str, delta: i64) -> Result<(), ApiError> {
        let cmd = SystemCmd::ChargeFileBytes {
            app_id: app_id.to_owned(),
            delta,
        };
        self.sys_write(&cmd).await.map(drop)
    }

    /// Gives back `bytes`: files that were never marked, or that retention collected.
    pub(crate) async fn refund_files(&self, app_id: &str, bytes: u64) {
        let Ok(delta) = i64::try_from(bytes).map(|b| -b) else {
            return;
        };
        if bytes == 0 {
            return;
        }
        if let Err(e) = self.count_file_bytes(app_id, delta).await {
            warn!(app = %app_id, status = e.status, code = %e.code, "file bytes not refunded");
        }
    }

    /// [`Self::refund_files`] in a task of its own, for a path that cannot wait.
    fn refund_files_later(&self, app_id: &str, bytes: u64) {
        let Some(node) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let app_id = app_id.to_owned();
        self.spawn_until_stopped(async move {
            node.refund_files(&app_id, bytes).await;
        });
    }

    /// Counts the new files of an entry about to be proposed, from a run's blocking thread, within
    /// [`CHARGE_WAIT`]. A charge that lands after the wait is refunded when its answer arrives.
    pub(super) fn charge_files(&self, app_id: &str, bytes: u64) -> Result<(), ApiError> {
        let node = self.this.lock().ok().and_then(|w| w.upgrade());
        let (Some(node), Ok(delta), Ok(runtime)) =
            (node, i64::try_from(bytes), Handle::try_current())
        else {
            return Err(files_unavailable());
        };
        let (answer, mut counted) = tokio::sync::oneshot::channel();
        let app = app_id.to_owned();
        drop(runtime.spawn(async move {
            let charge = node.count_file_bytes(&app, delta).await;
            if let Err(Ok(())) = answer.send(charge) {
                node.refund_files(&app, bytes).await;
            }
        }));
        let wait = async {
            match tokio::time::timeout(CHARGE_WAIT, &mut counted).await {
                Ok(Ok(charge)) => Some(charge),
                Ok(Err(_)) => None,
                Err(_) => {
                    // Closing first leaves one owner for a charge that lands in the gap.
                    counted.close();
                    warn!(
                        app = %app_id,
                        limit_ms = CHARGE_WAIT.as_millis() as u64,
                        "new files were not counted against the quota in time"
                    );
                    if let Ok(Ok(())) = counted.try_recv() {
                        self.refund_files_later(app_id, bytes);
                    }
                    None
                }
            }
        };
        off_workers(|| block_on(&runtime, wait))
            .flatten()
            .unwrap_or_else(|| Err(files_unavailable()))
    }

    /// Undoes what a logged entry that did not commit stored and counted.
    pub(super) fn discard(&self, app_id: &str, stored: Stored) {
        let (charged, outputs) = (stored.charged, stored.outputs);
        if !stored.segments.is_empty() {
            self.discard_bytes(app_id, stored, outputs);
        }
        if charged > 0 {
            self.refund_files_later(app_id, charged);
        }
    }
}

/// A segment stored on this node, as a blob to push.
pub(super) fn segment_blob(hash: &[u8; 32]) -> Blob {
    Blob {
        id: hex::encode(hash),
        bytes: None,
    }
}

/// The segments of `file` as pushable blobs, leaving the hashes in place.
pub(super) fn blobs_of(file: &mut NewFile) -> Vec<Blob> {
    (file.segments.iter_mut())
        .map(|s| Blob {
            id: hex::encode(s.hash),
            bytes: Some(std::mem::take(&mut s.bytes))
                .filter(|b| !b.is_empty())
                .map(Into::into),
        })
        .collect()
}

/// What `blobs` hold, as a [`Stored`] to delete.
pub(super) fn stored_of_blobs(blobs: &[Blob]) -> Stored {
    Stored {
        segments: blobs.iter().map(|b| b.id.clone()).collect(),
        ..Stored::default()
    }
}

/// Whether a peer's uploader is an account id: printable ASCII, at most [`MAX_UPLOADER_BYTES`].
pub(crate) fn valid_uploader(who: &str) -> bool {
    !who.is_empty() && who.len() <= MAX_UPLOADER_BYTES && who.bytes().all(|b| b.is_ascii_graphic())
}

/// Whether the app holds the blob with hex id `id`: a file registered by a final or an upload.
pub(super) fn holds_file(m: &AppMachine, id: &str) -> bool {
    parse_hex32(id).is_some_and(|raw| m.holds_blob(&raw))
}

/// Why an upload did not finish on this node.
pub(super) enum Upload {
    Refused(ApiError),
    /// This node does not lead the app; the leader's address, if known.
    Elsewhere(Option<String>),
}

/// Reads a sealed file through the provider a compute run reads with, the only reader a guest
/// has. Opens it `open` times at once and reads the first. Tests only.
#[cfg(feature = "testing")]
impl Node {
    pub fn read_sealed_file(&self, app_id: &str, id: &str, open: usize) -> Result<Vec<u8>, String> {
        let blobs = self
            .hosted(app_id)
            .map(|g| g.read_local(|m, _| Arc::clone(&m.state.component.blobs.records)))
            .unwrap_or_default();
        off_workers(|| {
            let files = NodeFiles::new(self, app_id, blobs, InvocationKind::Action);
            let open_one = || {
                files.open(id).map_err(|e| match e {
                    FileError::Failed(reason) => reason,
                    FileError::Unavailable => calimero_app_host::FILE_UNAVAILABLE.to_owned(),
                })
            };
            let mut readers = (0..open.max(1))
                .map(|_| open_one())
                .collect::<Result<Vec<_>, _>>()?;
            let mut bytes = Vec::new();
            loop {
                let chunk = readers[0].read(1 << 20).map_err(|e| match e {
                    ReadError::Failed(reason) => reason,
                    ReadError::Unavailable => calimero_app_host::FILE_UNAVAILABLE.to_owned(),
                    ReadError::Corrupt => calimero_app_host::FILE_CORRUPT.to_owned(),
                })?;
                if chunk.is_empty() {
                    return Ok(bytes);
                }
                bytes.extend_from_slice(&chunk);
            }
        })
    }
}

impl Node {
    /// Writes `count` files of `len` bytes through the writers a run's files use, all at once in
    /// small pieces, and answers their ids. Tests only.
    #[cfg(feature = "testing")]
    pub fn write_test_files(
        &self,
        app_id: &str,
        count: usize,
        len: usize,
    ) -> Result<Vec<String>, String> {
        let failed = |e: FileError| format!("{e:?}");
        off_workers(|| {
            let files = NodeFiles::new(self, app_id, Blobs::default(), InvocationKind::Call);
            let mut writers = (0..count)
                .map(|_| files.create())
                .collect::<Result<Vec<_>, _>>()
                .map_err(failed)?;
            // A byte of its own per writer: the same bytes would be one file.
            let pieces: Vec<Vec<u8>> = (0..count).map(|i| vec![i as u8; 64 * 1024]).collect();
            for _ in 0..len / (64 * 1024) {
                for (writer, piece) in writers.iter_mut().zip(&pieces) {
                    writer.write(piece).map_err(failed)?;
                }
            }
            (writers.into_iter())
                .map(|w| w.finish().map(|f| f.id).map_err(failed))
                .collect()
        })
    }

    /// The most bytes pushes to replicas held at once. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn push_bytes_peak(&self) -> usize {
        MAX_PUSH_BYTES
            - self
                .probes
                .push_low
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The most bytes the new files of runs held at once. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pending_file_bytes_peak(&self) -> usize {
        MAX_PENDING_FILE_BYTES
            - self
                .probes
                .pending_low
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Runs the cleanup of compute output segments `hashes` as a losing leader would. Tests only.
    #[cfg(feature = "testing")]
    pub async fn clean_up_outputs(&self, app_id: &str, hashes: Vec<String>) {
        self.delete_unmarked_outputs(app_id, hashes).await;
    }
}

#[cfg(test)]
mod tests;
