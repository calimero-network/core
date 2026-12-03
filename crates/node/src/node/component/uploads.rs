//! Upload sessions: a file arrives in parts of `PART_BYTES`, one segment each, through a session the leader keeps.
//! Parts are pushed to a majority in the background; the quota is charged and the mark committed once, at `complete`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use calimero_app_host::MAX_FILE_BYTES;
use calimero_log::Group;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::compute::path_of;
use super::files::{
    files_unavailable, is_key_uploader, owner_of, segment_blob, uploaded, Stored, Upload, Uploaded,
    FILES_UNAVAILABLE,
};
use crate::app::AppMachine;
use crate::component::{parse_hex32, FileMark};
use crate::error::ApiError;
use crate::files::{file_id, SegmentWriter, PART_BYTES, SEGMENT_BYTES};
use crate::node::{off_workers, Node};
use crate::types::{AppRecord, Caller};

/// Sessions one app holds at once on its leader.
const MAX_UPLOADS_PER_APP: usize = 4;
/// Files one pipeline key may upload, held and in flight together.
const MAX_KEY_UPLOADS: usize = 1_000;
/// Plaintext bytes one pipeline key may upload, held and in flight together.
const MAX_KEY_UPLOAD_BYTES: u64 = 1 << 30;
/// Request bodies one app may have in flight on its leader, apart from upload sessions.
const MAX_BODIES_PER_APP: usize = 8;
/// Request bodies one account may have in flight on an app's leader, its keys together.
const MAX_CALLER_BODIES: usize = 2;
/// Plaintext bytes of the bodies one account may have in flight on an app's leader.
const MAX_CALLER_BODY_BYTES: u64 = 2 * PART_BYTES as u64;
/// Bytes of one account's bodies, per app, that no file kept in the window: beyond it, no body begins.
pub(super) const MAX_UNUSED_BODY_BYTES: u64 = 256 << 20;
/// An app's ceiling over all accounts, in account caps: sign-ups do not multiply it past this.
const APP_UNUSED_BODY_CAPS: u64 = 16;
/// The least a body counts toward that cap: it holds a segment and an entry, however short.
const MIN_UNUSED_BODY_BYTES: u64 = PART_BYTES as u64;
/// How long an unused body counts: the sweep frees its disk after the same time.
const UNUSED_BODY_WINDOW_MS: u64 = crate::node::segments::SEGMENT_GRACE.as_millis() as u64;
/// Sessions one node holds at once.
const MAX_UPLOADS_PER_NODE: usize = 32;
/// Plaintext bytes the open sessions of one leader may declare together.
const MAX_UPLOAD_BYTES_IN_FLIGHT: u64 = 16 << 30;
/// A session with no part for this long ends.
const UPLOAD_IDLE: Duration = Duration::from_secs(15 * 60);
/// A session ends this long after it began, whatever it does.
const UPLOAD_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// Segments one session may have stored but not yet on a majority.
pub(super) const UPLOAD_WINDOW: usize = 4;
/// The longest a part waits for its segment to reach a majority.
const PART_PUSH_WAIT: Duration = Duration::from_secs(20);
/// The longest `complete` waits for every segment to reach a majority.
pub(super) const COMPLETE_WAIT: Duration = Duration::from_secs(20);
/// The first wait before a failed background push is tried again; it doubles up to the second.
const PUSH_RETRY_FIRST: Duration = Duration::from_millis(200);
const PUSH_RETRY_MAX: Duration = Duration::from_secs(5);
/// The longest a follower waits for the leader's answer to a forwarded upload request.
pub(super) const PART_FORWARD_TIMEOUT: Duration = Duration::from_secs(25);
/// Characters of an upload id: 16 random bytes in unpadded base64url.
const UPLOAD_ID_LEN: usize = 22;
/// The code of an answer about a session that does not exist.
const UNKNOWN_CODE: &str = "UPLOAD_UNKNOWN";
/// The code of a call whose byte body did not reach a majority of the app's replicas.
const BYTES_UNAVAILABLE: &str = "BYTES_UNAVAILABLE";
/// The idempotency key `complete` commits its mark under; a retried `complete` replays it.
const COMPLETE_KEY: &str = "upload-";

const _: () = assert!(
    PART_PUSH_WAIT.as_millis() < PART_FORWARD_TIMEOUT.as_millis()
        && COMPLETE_WAIT.as_millis() < PART_FORWARD_TIMEOUT.as_millis()
        && PART_FORWARD_TIMEOUT.as_secs() < 30
);
// A failed push is tried again within one `complete` wait: once the replicas take segments,
// one retried `complete` lands.
const _: () = assert!(PUSH_RETRY_MAX.as_millis() < COMPLETE_WAIT.as_millis());
// Session segments are not pinned: the sweep's grace must outlive any session.
const _: () = assert!(UPLOAD_TTL.as_secs() < crate::node::segments::SEGMENT_GRACE.as_secs());

/// `429 code` when a caller that has `files` files and `bytes` bytes may not add one of `size`
/// bytes under `(max_files, max_bytes)`.
fn room(
    (files, bytes, size): (usize, u64, u64),
    (max_files, max_bytes): (usize, u64),
    (code, why): (&str, &str),
) -> Result<(), ApiError> {
    if files >= max_files || bytes.saturating_add(size) > max_bytes {
        return Err(ApiError::new(429, code, why));
    }
    Ok(())
}

fn key_room(files: usize, bytes: u64, size: u64) -> Result<(), ApiError> {
    room(
        (files, bytes, size),
        (MAX_KEY_UPLOADS, MAX_KEY_UPLOAD_BYTES),
        (
            "KEY_UPLOAD_LIMIT",
            "this pipeline key has uploaded as much as it may",
        ),
    )
}

/// What a body of `size` bytes counts as toward the unused-body caps.
fn unused_cost(size: u64) -> u64 {
    size.max(MIN_UNUSED_BODY_BYTES)
}

/// `429` when `unused` bytes no call kept, the `in_flight` bodies and this `size` pass `cap`.
fn unused_room(cap: u64, unused: u64, in_flight: u64, size: u64) -> Result<(), ApiError> {
    if unused.saturating_add(in_flight).saturating_add(size) > cap {
        return Err(ApiError::new(
            429,
            "TOO_MANY_UNUSED_BODIES",
            "this account or app has as many request bodies that no call kept as it may; wait or send fewer",
        ));
    }
    Ok(())
}

fn body_room(bodies: usize, bytes: u64, size: u64) -> Result<(), ApiError> {
    room(
        (bodies, bytes, size),
        (MAX_CALLER_BODIES, MAX_CALLER_BODY_BYTES),
        (
            "TOO_MANY_BODIES",
            "this caller has as many request bodies in flight as it may",
        ),
    )
}

/// `503 BYTES_UNAVAILABLE`: [`files_unavailable`] for a call's byte body, with `Retry-After`.
pub(crate) fn bytes_unavailable() -> ApiError {
    let mut e = files_unavailable();
    e.code = BYTES_UNAVAILABLE.to_owned();
    e.message = "the replicas could not take the body; retry with the same key".to_owned();
    e.retry_after = Some(1);
    e
}

/// What an upload request asks, as it travels from the node that got it to the leader.
pub(crate) enum UploadOp {
    Begin {
        size: u64,
        /// The file's content type, checked ([`calimero_app_host::is_content_type`]) by the
        /// route that took it.
        content_type: Option<String>,
    },
    Part {
        upload: String,
        k: usize,
        bytes: Bytes,
    },
    Status {
        upload: String,
    },
    Complete {
        upload: String,
    },
    /// A call's body: a session of one part that `Complete` answers as the mark and keeps, and
    /// `Abort` ends once the call is over.
    BeginBody {
        size: u64,
        /// As on `Begin`: the type the request named, kept only when it is a valid one.
        content_type: Option<String>,
    },
    Abort {
        upload: String,
    },
}

/// The peer path that begins a session of `size` bytes, naming its content type if it has one.
fn begin_path(
    route: &str,
    (app_id, account): (&str, &str),
    size: u64,
    content_type: &Option<String>,
) -> String {
    let at = path_of(&["internal", route, app_id, account, &size.to_string()]);
    let Some(content_type) = content_type else {
        return at;
    };
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("contentType", content_type)
        .finish();
    format!("{at}?{query}")
}

impl UploadOp {
    /// The peer request that carries this op to the leader.
    fn request(&self, app_id: &str, account: &str) -> (Method, String, Option<Bytes>) {
        let path =
            |tail: &[&str]| path_of(&[&["internal", "upload", app_id, account], tail].concat());
        match self {
            Self::Begin { size, content_type } => (
                Method::POST,
                begin_path("upload-begin", (app_id, account), *size, content_type),
                None,
            ),
            Self::Part { upload, k, bytes } => (
                Method::PUT,
                path(&[upload, &k.to_string()]),
                Some(bytes.clone()),
            ),
            Self::Status { upload } => (Method::GET, path(&[upload]), None),
            Self::Complete { upload } => (Method::POST, path(&[upload, "complete"]), None),
            Self::BeginBody { size, content_type } => (
                Method::POST,
                begin_path("upload-begin-body", (app_id, account), *size, content_type),
                None,
            ),
            Self::Abort { upload } => (Method::DELETE, path(&[upload]), None),
        }
    }

    /// `404` unless the session id it names is one [`new_upload_id`] mints.
    fn checked(&self) -> Result<(), ApiError> {
        match self {
            Self::Part { upload, .. }
            | Self::Status { upload }
            | Self::Complete { upload }
            | Self::Abort { upload }
                if !is_upload_id(upload) =>
            {
                Err(unknown())
            }
            _ => Ok(()),
        }
    }
}

/// What an account's bodies came to, as `(app, account)` to `(time ms, bytes, blob id)`: each
/// counts until the app holds its file, however late the call that records it ends.
type Unused = HashMap<(String, String), Vec<(u64, u64, [u8; 32])>>;

/// The sessions this node holds as an app leader, and the bodies they carried that no file kept.
// shortcut: in memory per leader, a leader change resets it; persist it if abuse across elections shows up
#[derive(Default)]
pub(crate) struct Uploads(Mutex<HashMap<String, Arc<Session>>>, Mutex<Unused>);

struct Session {
    id: String,
    app_id: String,
    payer: String,
    account: String,
    size: u64,
    parts: usize,
    began_ms: u64,
    last_ms: AtomicU64,
    /// Whether each sealed segment is on a majority; the background pushes set it.
    pushed: Mutex<Vec<bool>>,
    /// A call's body: bounded per account and never committed by a `complete`.
    body: bool,
    /// Woken when a push lands or the session ends.
    progress: tokio::sync::Notify,
    /// Ended: it answers as unknown and its pushes stop.
    ended: AtomicBool,
    state: tokio::sync::Mutex<State>,
}

#[derive(Default)]
struct State {
    writer: Option<SegmentWriter>,
    /// Segment `k` is part `k`'s.
    segments: Vec<[u8; 32]>,
    /// SHA-256 of each part's plaintext, to tell a resent part from another.
    part_hashes: Vec<[u8; 32]>,
    /// The background pushes, one per segment.
    tasks: Vec<JoinHandle<()>>,
    /// Parts the client holds an answer for.
    acked: usize,
    finished: Option<Finished>,
    /// The quota was charged; a retried `complete` must not charge again.
    charged: bool,
    /// The content type the session began with, which the file's mark carries.
    content_type: Option<String>,
}

struct Finished {
    size: u64,
    sha256: [u8; 32],
}

/// Why a session cannot be begun.
#[derive(Debug, PartialEq, Eq)]
enum Refused {
    App,
    Node,
    InFlight,
}

/// Whether a session of `size` bytes, a body's or not, may begin on `app` beside the open ones
/// `(app, size, body)`.
fn admit(open: &[(&str, u64, bool)], app: &str, (size, body): (u64, bool)) -> Result<(), Refused> {
    let cap = if body {
        MAX_BODIES_PER_APP
    } else {
        MAX_UPLOADS_PER_APP
    };
    if open
        .iter()
        .filter(|(a, _, b)| *a == app && *b == body)
        .count()
        >= cap
    {
        return Err(Refused::App);
    }
    if open.len() >= MAX_UPLOADS_PER_NODE {
        return Err(Refused::Node);
    }
    let declared: u64 = open.iter().map(|(_, s, _)| s).sum();
    if declared.saturating_add(size) > MAX_UPLOAD_BYTES_IN_FLIGHT {
        return Err(Refused::InFlight);
    }
    Ok(())
}

/// Whether a session begun at `began_ms` and last given a part at `last_ms` has run out by `now_ms`.
fn lapsed(began_ms: u64, last_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(last_ms) >= UPLOAD_IDLE.as_millis() as u64
        || now_ms.saturating_sub(began_ms) >= UPLOAD_TTL.as_millis() as u64
}

fn parts_of(size: u64) -> usize {
    usize::try_from(size.div_ceil(PART_BYTES as u64).max(1)).unwrap_or(usize::MAX)
}

fn new_upload_id() -> String {
    calimero_identity::b64url(&calimero_identity::random::<16>())
}

fn is_upload_id(id: &str) -> bool {
    id.len() == UPLOAD_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn unknown() -> ApiError {
    ApiError::new(404, UNKNOWN_CODE, "no such upload: begin another")
}

/// A refusal that names the next part the session expects (`details.next`).
pub(crate) fn refusal(status: u16, code: &str, message: &str, next: usize) -> ApiError {
    ApiError::new(status, code, message).with_details(json!({ "next": next }))
}

/// A call's body held on the app's leader; dropping it, on any exit, ends the session.
pub struct BodyHold {
    node: Arc<Node>,
    app: AppRecord,
    account: String,
    upload: String,
}

impl Drop for BodyHold {
    fn drop(&mut self) {
        let (node, app, account) = (
            Arc::clone(&self.node),
            self.app.clone(),
            self.account.clone(),
        );
        let upload = std::mem::take(&mut self.upload);
        // Outside a runtime the session lapses on its own.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            drop(rt.spawn(async move {
                let _ended = node
                    .upload_op(&app, &account, UploadOp::Abort { upload })
                    .await;
            }));
        }
    }
}

impl Session {
    fn expires_at(&self) -> u64 {
        let idle = self.last_ms.load(Ordering::Relaxed) + UPLOAD_IDLE.as_millis() as u64;
        idle.min(self.began_ms + UPLOAD_TTL.as_millis() as u64) / 1000
    }

    fn view(&self) -> UploadView {
        UploadView {
            upload_id: self.id.clone(),
            part_bytes: PART_BYTES as u64,
            parts: self.parts,
            expires_at: self.expires_at(),
        }
    }

    /// Waits until `ready` holds of the segments' push states, for at most `wait`.
    async fn wait_until(
        &self,
        wait: Duration,
        ready: impl Fn(&[bool]) -> bool + Send,
    ) -> Result<(), ApiError> {
        let deadline = Instant::now() + wait;
        loop {
            let woken = self.progress.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.ended.load(Ordering::SeqCst) {
                return Err(unknown());
            }
            let done = {
                let held = (self.pushed.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
                ready(&held)
            };
            if done {
                return Ok(());
            }
            if tokio::time::timeout_at(deadline, woken).await.is_err() {
                return Err(files_unavailable());
            }
        }
    }

    /// The length part `k` must have: a whole part, but for the last.
    fn part_len(&self, k: usize) -> usize {
        if k + 1 < self.parts {
            PART_BYTES
        } else {
            usize::try_from(self.size - (k * PART_BYTES) as u64).unwrap_or(usize::MAX)
        }
    }
}

impl Node {
    /// Runs an upload request on the app's leader, here or one hop away.
    pub(crate) async fn upload_op(
        &self,
        app: &AppRecord,
        account: &str,
        op: UploadOp,
    ) -> Result<Value, ApiError> {
        op.checked()?;
        let deadline = Instant::now() + self.upload_op_wait();
        let mut last = ApiError::unavailable("no replica of the app answered");
        let mut leader: Option<String> = None;
        while Instant::now() < deadline {
            let done = if let Some(addr) = leader.take() {
                self.forward_upload_op(&addr, &app.app_id, account, &op)
                    .await
            } else if let Some(g) = self.replica_group(app) {
                match self.upload_op_local(&g, app, account, &op).await {
                    Err(Upload::Elsewhere(Some(addr))) => {
                        leader = Some(addr);
                        continue;
                    }
                    Err(Upload::Elsewhere(None)) => {
                        Err(ApiError::unavailable("the app has no leader yet"))
                    }
                    Ok(v) => return Ok(v),
                    Err(Upload::Refused(e) | Upload::Unknown(e)) => return Err(e),
                }
            } else if let Some(addr) = self.other_replica(app) {
                self.forward_upload_op(&addr, &app.app_id, account, &op)
                    .await
            } else {
                Err(last.clone())
            };
            match done {
                Err(e) if e.code == super::files::NOT_LEADER => {
                    leader = e.details["leaderUrl"].as_str().map(str::to_owned);
                    if leader.is_some() {
                        continue;
                    }
                    last = e;
                }
                Err(e) if e.code == "UNAVAILABLE" => last = e,
                done => return done,
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Err(last)
    }

    /// A file of at most one part in one request: a session of one part, begun, filled and
    /// completed. A leader change starts it over; a failure ends the session.
    pub(crate) async fn upload_file(
        &self,
        app: &AppRecord,
        bytes: Bytes,
        account: &str,
        content_type: Option<String>,
    ) -> Result<Uploaded, ApiError> {
        if bytes.len() > PART_BYTES {
            return Err(crate::node::part_too_large());
        }
        let deadline = Instant::now() + PART_FORWARD_TIMEOUT;
        while Instant::now() < deadline {
            let begin = UploadOp::Begin {
                size: bytes.len() as u64,
                content_type: content_type.clone(),
            };
            let begun = self.upload_op(app, account, begin).await?;
            let upload = begun["uploadId"].as_str().unwrap_or_default().to_owned();
            match self
                .upload_one_part(app, account, &upload, bytes.clone(), deadline)
                .await
            {
                Err(e) if e.code == UNKNOWN_CODE => {}
                done => {
                    if done.is_err() {
                        let abort = UploadOp::Abort { upload };
                        let _ended = self.upload_op(app, account, abort).await;
                    }
                    return done;
                }
            }
        }
        Err(ApiError::unavailable("the app's leader kept changing"))
    }

    /// A call's byte body on a majority of the app's voters, unlogged and uncharged: its mark. It
    /// stays counted and kept until the hold drops, then goes unless an entry records it.
    pub async fn store_body(
        &self,
        app: &AppRecord,
        bytes: Bytes,
        account: &str,
        content_type: Option<String>,
    ) -> Result<(FileMark, BodyHold), ApiError> {
        if bytes.len() > PART_BYTES {
            return Err(crate::node::part_too_large());
        }
        let this = self.this.lock().ok().and_then(|w| w.upgrade());
        let begin = UploadOp::BeginBody {
            size: bytes.len() as u64,
            content_type,
        };
        let begun = self.upload_op(app, account, begin).await?;
        let upload = begun["uploadId"].as_str().unwrap_or_default().to_owned();
        let hold = BodyHold {
            node: this.ok_or_else(|| ApiError::unavailable("the node is stopping"))?,
            app: app.clone(),
            account: account.to_owned(),
            upload: upload.clone(),
        };
        let part = UploadOp::Part {
            upload: upload.clone(),
            k: 0,
            bytes,
        };
        let sealed = async {
            let _next = self.upload_op(app, account, part).await?;
            self.upload_op(app, account, UploadOp::Complete { upload })
                .await
        }
        .await
        .map_err(|e| {
            if e.code == FILES_UNAVAILABLE {
                bytes_unavailable()
            } else {
                e
            }
        })?;
        let mark =
            serde_json::from_value(sealed).map_err(|e| ApiError::internal(&e.to_string()))?;
        Ok((mark, hold))
    }

    /// Sends the only part and completes, retrying a `complete` that answered `503` until `deadline`.
    async fn upload_one_part(
        &self,
        app: &AppRecord,
        account: &str,
        upload: &str,
        bytes: Bytes,
        deadline: Instant,
    ) -> Result<Uploaded, ApiError> {
        let upload = upload.to_owned();
        let part = UploadOp::Part {
            upload: upload.clone(),
            k: 0,
            bytes,
        };
        let _next = self.upload_op(app, account, part).await?;
        loop {
            let complete = UploadOp::Complete {
                upload: upload.clone(),
            };
            match self.upload_op(app, account, complete).await {
                Err(e) if e.code == "UNAVAILABLE" && Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                done => {
                    return done.and_then(|v| {
                        serde_json::from_value(v).map_err(|e| ApiError::internal(&e.to_string()))
                    });
                }
            }
        }
    }

    /// [`Self::upload_op`] as a peer asks it, one hop: a node that does not lead the app names
    /// the leader (`421`) instead of passing the request on.
    pub(crate) async fn upload_op_here(
        &self,
        app_id: &str,
        account: &str,
        op: UploadOp,
    ) -> Result<Value, ApiError> {
        op.checked()?;
        let app = self
            .sys(|s| s.apps.get(app_id).cloned())
            .ok_or_else(|| ApiError::unavailable("no such app"))?;
        let g = self
            .hosted(app_id)
            .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
        match self.upload_op_local(&g, &app, account, &op).await {
            Ok(v) => Ok(v),
            Err(Upload::Refused(e) | Upload::Unknown(e)) => Err(e),
            Err(Upload::Elsewhere(Some(addr))) => Err(crate::api::not_leader(
                "send this to the app group's leader",
                None,
                &addr,
            )),
            Err(Upload::Elsewhere(None)) => Err(ApiError::unavailable("the app has no leader yet")),
        }
    }

    async fn forward_upload_op(
        &self,
        addr: &str,
        app_id: &str,
        account: &str,
        op: &UploadOp,
    ) -> Result<Value, ApiError> {
        let (method, path, body) = op.request(app_id, account);
        let send = async {
            let resp = self.peer_raw(addr, method, &path, body).await?;
            eyre::Result::Ok(resp.json::<Value>().await?)
        };
        let sent: Result<eyre::Result<Value>, _> =
            tokio::time::timeout(PART_FORWARD_TIMEOUT, send).await;
        match sent {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(e
                .downcast::<ApiError>()
                .unwrap_or_else(|e: eyre::Report| ApiError::unavailable(&e.to_string()))),
            Err(_) => Err(ApiError::unavailable(
                "the app's leader did not answer in time",
            )),
        }
    }

    /// The request on the app's leader; [`Upload::Elsewhere`] when this node is not it.
    async fn upload_op_local(
        &self,
        g: &Group<AppMachine>,
        app: &AppRecord,
        account: &str,
        op: &UploadOp,
    ) -> Result<Value, Upload> {
        let status = g.status();
        if !status.is_leader {
            self.drop_sessions_of(&app.app_id);
            let leader = status
                .leader
                .and_then(|id| self.sys(|s| s.nodes.get(&id).map(|n| n.addr.clone())));
            return Err(Upload::Elsewhere(leader));
        }
        let (app_id, now) = (app.app_id.as_str(), self.app_clock().now_ms());
        let done: Result<Value, ApiError> = async {
            match op {
                UploadOp::Begin { size, content_type } => {
                    let held = if is_key_uploader(account) {
                        g.read_local(|m, _| m.uploaded_by(account))
                    } else {
                        (0, 0)
                    };
                    self.begin_upload(
                        app,
                        account,
                        (*size, content_type.clone()),
                        now,
                        held,
                        false,
                    )
                }
                UploadOp::BeginBody { size, content_type } => {
                    let sized = (*size, content_type.clone());
                    self.begin_upload(app, account, sized, now, (0, 0), true)
                }
                UploadOp::Complete { upload } => {
                    self.complete_upload(g, app, account, upload, now).await
                }
                UploadOp::Part { upload, k, bytes } => {
                    let session = self.session(upload, app_id, account, now)?;
                    session.last_ms.store(now, Ordering::Relaxed);
                    self.take_part(&session, *k, bytes).await
                }
                UploadOp::Status { upload } => {
                    let session = self.session(upload, app_id, account, now)?;
                    let next = session.state.lock().await.acked;
                    Ok(json!(UploadStatus {
                        upload: session.view(),
                        size: session.size,
                        next,
                    }))
                }
                UploadOp::Abort { upload } => {
                    let session = self.session(upload, app_id, account, now)?;
                    self.end(&session);
                    Ok(json!({}))
                }
            }
        }
        .await;
        done.map_err(Upload::Refused)
    }

    /// The session `id` of `account` on `app_id`, unless it ran out (then it ends).
    fn session(
        &self,
        id: &str,
        app_id: &str,
        account: &str,
        now: u64,
    ) -> Result<Arc<Session>, ApiError> {
        let found = (self.uploads.0.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .filter(|s| s.app_id == app_id && s.account == account)
            .cloned()
            .ok_or_else(unknown)?;
        if lapsed(found.began_ms, found.last_ms.load(Ordering::Relaxed), now) {
            self.end(&found);
            return Err(unknown());
        }
        Ok(found)
    }

    /// A session for a file of `size` bytes; `held` is the files and bytes `account` already
    /// uploaded, which a pipeline key's open sessions add to under [`MAX_KEY_UPLOADS`] and
    /// [`MAX_KEY_UPLOAD_BYTES`], judged where the session is inserted.
    fn begin_upload(
        &self,
        app: &AppRecord,
        account: &str,
        (size, content_type): (u64, Option<String>),
        now: u64,
        held: (usize, u64),
        body: bool,
    ) -> Result<Value, ApiError> {
        if size > MAX_FILE_BYTES {
            return Err(crate::node::file_too_large());
        }
        let payer = crate::usage::payer(app);
        let (used, quota) = self.sys(|s| (s.file_bytes(&payer), s.payer_quotas(&payer).2));
        let mut open = self
            .uploads
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let others: Vec<(&str, u64, bool)> = (open.values())
            .map(|s| (s.app_id.as_str(), s.size, s.body))
            .collect();
        admit(&others, &app.app_id, (size, body)).map_err(|why| {
            let what = match why {
                Refused::App => "this app holds as many uploads as it may",
                Refused::Node => "this node holds as many uploads as it may",
                Refused::InFlight => "this node's open uploads declare as many bytes as it may",
            };
            ApiError::new(429, "TOO_MANY_UPLOADS", what)
        })?;
        if is_key_uploader(account) {
            let mine = open
                .values()
                .filter(|s| s.app_id == app.app_id && s.account == account);
            let (files, bytes) = mine.fold(held, |(n, b), s| (n + 1, b.saturating_add(s.size)));
            key_room(files, bytes, size)?;
        }
        if body {
            let mine = || {
                open.values().filter(|s| {
                    s.body && s.app_id == app.app_id && owner_of(&s.account) == owner_of(account)
                })
            };
            let (bodies, bytes) = mine().fold((0, 0), |(n, b), s| (n + 1, b + s.size));
            body_room(bodies, bytes, size)?;
            let key = (app.app_id.clone(), owner_of(account).to_owned());
            let in_flight = mine().map(|s| unused_cost(s.size)).sum();
            let (unused, app_unused) = self.unused_now(&key, now);
            unused_room(self.unused_cap(), unused, in_flight, unused_cost(size))?;
            let app_cap = self.unused_cap().saturating_mul(APP_UNUSED_BODY_CAPS);
            let app_in_flight = (open.values())
                .filter(|s| s.body && s.app_id == app.app_id)
                .map(|s| unused_cost(s.size))
                .sum();
            unused_room(app_cap, app_unused, app_in_flight, unused_cost(size))?;
        }
        let declared: u64 = (open.values())
            .filter(|s| s.payer == payer)
            .map(|s| s.size)
            .sum();
        if used.saturating_add(declared).saturating_add(size) > quota {
            return Err(ApiError::new(
                429,
                "QUOTA_EXCEEDED",
                "the file would pass the quota",
            ));
        }
        let session = Arc::new(Session {
            id: new_upload_id(),
            app_id: app.app_id.clone(),
            payer,
            account: account.to_owned(),
            size,
            parts: parts_of(size),
            began_ms: now,
            last_ms: AtomicU64::new(now),
            pushed: Mutex::default(),
            body,
            progress: tokio::sync::Notify::new(),
            ended: AtomicBool::new(false),
            state: tokio::sync::Mutex::new(State {
                writer: Some(SegmentWriter::new()),
                content_type,
                ..State::default()
            }),
        });
        let view = json!(session.view());
        let _none = open.insert(session.id.clone(), session);
        Ok(view)
    }

    /// Part `k`: sealed into its segment and stored here, then pushed in the background; the
    /// answer waits only for a slot in the session's window.
    async fn take_part(
        &self,
        session: &Arc<Session>,
        k: usize,
        bytes: &Bytes,
    ) -> Result<Value, ApiError> {
        let mut st = session.state.lock().await;
        if session.ended.load(Ordering::SeqCst) {
            return Err(unknown());
        }
        let hash = off_workers(|| calimero_identity::sha256(bytes));
        if k < st.part_hashes.len() {
            if st.part_hashes[k] != hash {
                return Err(refusal(
                    409,
                    "PART_CONFLICT",
                    "part is not the one sent before",
                    st.acked,
                ));
            }
            if k < st.acked {
                return Ok(json!(PartTaken { next: k + 1 }));
            }
        } else if k == st.part_hashes.len() && st.acked == k && k < session.parts {
            if bytes.len() != session.part_len(k) {
                return Err(ApiError::bad_request(
                    "BAD_PART",
                    "part is not the length it must be",
                ));
            }
            self.seal_part(session, &mut st, bytes, hash)?;
            self.spawn_push(session, &mut st, k);
        } else {
            return Err(refusal(
                409,
                "PART_OUT_OF_ORDER",
                "send the next part first",
                st.acked,
            ));
        }
        let window = self.upload_window();
        let in_window = |pushed: &[bool]| pushed.iter().filter(|p| !**p).count() <= window;
        session.wait_until(PART_PUSH_WAIT, in_window).await?;
        st.acked = st.acked.max(k + 1);
        Ok(json!(PartTaken { next: k + 1 }))
    }

    #[cfg(feature = "testing")]
    fn unused_cap(&self) -> u64 {
        self.probes.unused_body_cap.load(Ordering::Relaxed)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    fn unused_cap(&self) -> u64 {
        MAX_UNUSED_BODY_BYTES
    }

    #[cfg(feature = "testing")]
    fn upload_window(&self) -> usize {
        self.probes.upload_window.load(Ordering::Relaxed)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    fn upload_window(&self) -> usize {
        UPLOAD_WINDOW
    }

    #[cfg(feature = "testing")]
    fn upload_op_wait(&self) -> Duration {
        *(self.probes.upload_op_wait.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    fn upload_op_wait(&self) -> Duration {
        PART_FORWARD_TIMEOUT
    }

    #[cfg(feature = "testing")]
    fn complete_wait(&self) -> Duration {
        *(self.probes.upload_complete_wait.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    fn complete_wait(&self) -> Duration {
        COMPLETE_WAIT
    }

    /// Pushes segment `k` to a majority in the background, with backoff, until it lands or the
    /// session ends.
    fn spawn_push(&self, session: &Arc<Session>, st: &mut State, k: usize) {
        let Some(node) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let session = Arc::clone(session);
        let blob = segment_blob(&st.segments[k]);
        st.tasks.push(tokio::spawn(async move {
            let mut backoff = PUSH_RETRY_FIRST;
            while !session.ended.load(Ordering::SeqCst) {
                let sent = node
                    .push_blobs(&session.app_id, std::slice::from_ref(&blob), PART_PUSH_WAIT)
                    .await;
                if sent.is_ok() {
                    let mut pushed =
                        (session.pushed.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
                    pushed[k] = true;
                    drop(pushed);
                    session.progress.notify_waiters();
                    return;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(PUSH_RETRY_MAX);
            }
        }));
    }

    /// Seals `bytes` as the next part and stores its segment here.
    fn seal_part(
        &self,
        session: &Arc<Session>,
        st: &mut State,
        bytes: &Bytes,
        hash: [u8; 32],
    ) -> Result<(), ApiError> {
        // Held only while the part is in memory: once stored it is on disk, however long the call.
        let held = u32::try_from(bytes.len() + SEGMENT_BYTES).map_err(|_| files_unavailable())?;
        let _budget = Arc::clone(&self.pending_file_bytes)
            .try_acquire_many_owned(held)
            .map_err(|_| files_unavailable())?;
        let last = st.part_hashes.len() + 1 == session.parts;
        // The writer has advanced by the time a store fails: a retry would seal the part twice.
        let sealed = off_workers(|| self.cut_part(st, bytes, last)).map_err(|e| {
            self.end(session);
            ApiError::internal(&e.to_string())
        })?;
        st.segments.push(sealed);
        st.part_hashes.push(hash);
        (session.pushed.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(false);
        Ok(())
    }

    /// The hash of the segment `bytes` close, stored here; the last part finishes the file.
    fn cut_part(&self, st: &mut State, bytes: &[u8], last: bool) -> eyre::Result<[u8; 32]> {
        let writer = st
            .writer
            .as_mut()
            .ok_or_else(|| eyre::eyre!("session closed"))?;
        let mut segments = if last {
            writer.write(bytes)?
        } else {
            writer.write_more(bytes)?
        };
        if last {
            let writer = st
                .writer
                .take()
                .ok_or_else(|| eyre::eyre!("session closed"))?;
            let done = writer.finish()?;
            st.finished = Some(Finished {
                size: done.size,
                sha256: done.sha256,
            });
            segments.push(done.last);
        }
        let [segment] =
            <[_; 1]>::try_from(segments).map_err(|_| eyre::eyre!("a part makes one segment"))?;
        #[cfg(feature = "testing")]
        if self
            .probes
            .segment_store_fault
            .swap(false, Ordering::Relaxed)
        {
            eyre::bail!("segment store failed (probe)");
        }
        self.disk()
            .put_segment(&hex::encode(segment.hash), &segment.bytes)?;
        Ok(segment.hash)
    }

    async fn complete_upload(
        &self,
        g: &Group<AppMachine>,
        app: &AppRecord,
        account: &str,
        upload: &str,
        now: u64,
    ) -> Result<Value, ApiError> {
        let key = format!("{}{COMPLETE_KEY}{upload}", crate::app::NODE_KEY_PREFIX);
        let Ok(session) = self.session(upload, &app.app_id, account, now) else {
            return replayed(g, &key, account).await;
        };
        let st = session.state.lock().await;
        if session.ended.load(Ordering::SeqCst) {
            drop(st);
            return replayed(g, &key, account).await;
        }
        if st.acked < session.parts {
            return Err(refusal(
                409,
                "UPLOAD_INCOMPLETE",
                "send every part first",
                st.acked,
            ));
        }
        session
            .wait_until(self.complete_wait(), |pushed| pushed.iter().all(|p| *p))
            .await?;
        if session.body {
            return Ok(json!(mark_of(&st)?));
        }
        self.finish_upload(g, &session, st, &key).await
    }

    /// Charges the file and commits its mark; the session ends unless the commit may yet land.
    async fn finish_upload(
        &self,
        g: &Group<AppMachine>,
        session: &Arc<Session>,
        mut st: tokio::sync::MutexGuard<'_, State>,
        key: &str,
    ) -> Result<Value, ApiError> {
        let delta =
            i64::try_from(session.size).map_err(|_| ApiError::internal("file too large"))?;
        let mark = mark_of(&st)?;
        // A file is named by its content: one the app holds already is charged already.
        let held = parse_hex32(&mark.id).is_some_and(|id| {
            g.read_local(|m, _| {
                (m.state.component.blobs.records.get(&id)).is_some_and(|r| r.file.is_some())
            })
        });
        if held {
            st.charged = true;
        }
        if !st.charged {
            match self.count_file_bytes(&session.app_id, delta).await {
                Ok(()) => st.charged = true,
                Err(e) if e.status == 429 => {
                    drop(st);
                    self.end(session);
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
        }
        match self
            .commit_mark(g, &session.app_id, mark, key, &session.account)
            .await
        {
            Ok(up) => {
                self.forget_session(session);
                session.ended.store(true, Ordering::SeqCst);
                serde_json::to_value(up).map_err(|e| ApiError::internal(&e.to_string()))
            }
            Err(Upload::Unknown(e)) => Err(e),
            Err(Upload::Elsewhere(_)) => {
                self.forget_session(session);
                session.ended.store(true, Ordering::SeqCst);
                Err(unknown())
            }
            Err(Upload::Refused(e)) => {
                self.forget_session(session);
                session.ended.store(true, Ordering::SeqCst);
                Err(e)
            }
        }
    }

    fn forget_session(&self, session: &Session) {
        let _gone = (self.uploads.0.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session.id);
    }

    /// Ends `session`: it answers as unknown at once, and once its pushes stopped its segments
    /// are deleted here; replicas sweep theirs. A charged session's go only if its mark is absent.
    fn end(&self, session: &Arc<Session>) {
        if session.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        self.forget_session(session);
        session.progress.notify_waiters();
        let Some(node) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let session = Arc::clone(session);
        drop(tokio::spawn(async move {
            let mut st = session.state.lock().await;
            for task in std::mem::take(&mut st.tasks) {
                let _stopped = task.await;
            }
            if session.body {
                node.note_unused_body(&session, &st);
            } else if st.charged {
                node.undo_unmarked(&session, &st).await;
            } else {
                let segments = st.segments.iter().map(hex::encode).collect();
                let stored = Stored {
                    segments,
                    ..Stored::default()
                };
                node.delete_files_later(&session.app_id, stored);
            }
        }));
    }

    /// Counts a body against its account's budget until the app holds its file, even one a call
    /// still running records after the hold ended; the segments are left to the sweep.
    fn note_unused_body(&self, session: &Session, st: &State) {
        let Some(id) = mark_of(st).ok().and_then(|m| parse_hex32(&m.id)) else {
            return;
        };
        if st.segments.is_empty() {
            return;
        }
        let key = (
            session.app_id.clone(),
            owner_of(&session.account).to_owned(),
        );
        let now = self.app_clock().now_ms();
        let mut unused = (self.uploads.1.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        let cost = unused_cost(session.size);
        unused.entry(key).or_default().push((now, cost, id));
    }

    /// What the bodies no file kept add up to at `now`: `key`'s, and its whole app's.
    fn unused_now(&self, key: &(String, String), now: u64) -> (u64, u64) {
        let g = self.hosted(&key.0);
        let held = |id: &[u8; 32]| {
            g.as_ref()
                .is_some_and(|g| g.read_local(|m, _| m.holds_blob(id)))
        };
        let mut unused = (self.uploads.1.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        let mine = unused_bytes(&mut unused, key, now, held);
        let keys: Vec<_> = (unused.keys().filter(|k| k.0 == key.0)).cloned().collect();
        let app = (keys.iter())
            .map(|k| unused_bytes(&mut unused, k, now, held))
            .sum();
        (mine, app)
    }

    /// Undoes the charge and the segments of a charged session whose mark did not commit; when
    /// that cannot be told, both stay.
    async fn undo_unmarked(&self, session: &Session, st: &State) {
        let (Ok(mark), Some(g)) = (mark_of(st), self.hosted(&session.app_id)) else {
            return;
        };
        if let Some((false, _)) = self.marked_after_barrier(&g, &mark.id).await {
            self.undo_upload(&session.app_id, &mark).await;
        }
    }

    /// What `account`'s bodies no file kept add up to on `app_id` now (feature `testing`).
    #[cfg(feature = "testing")]
    pub fn unused_body_bytes(&self, app_id: &str, account: &str) -> u64 {
        let key = (app_id.to_owned(), owner_of(account).to_owned());
        self.unused_now(&key, self.app_clock().now_ms()).0
    }

    /// How many sessions this node holds (feature `testing`).
    #[cfg(feature = "testing")]
    pub fn open_uploads(&self) -> usize {
        (self.uploads.0.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Ends the sessions of `app_id`: this node no longer leads it.
    fn drop_sessions_of(&self, app_id: &str) {
        let held: Vec<Arc<Session>> = (self.uploads.0.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|s| s.app_id == app_id)
            .cloned()
            .collect();
        for session in &held {
            self.end(session);
        }
    }

    /// Ends the sessions that ran out or whose app this node no longer leads.
    pub(crate) fn expire_uploads(&self) {
        let now = self.app_clock().now_ms();
        let held: Vec<Arc<Session>> = (self.uploads.0.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for session in &held {
            let leads = self
                .hosted(&session.app_id)
                .is_some_and(|g| g.status().is_leader);
            if !leads
                || lapsed(
                    session.began_ms,
                    session.last_ms.load(Ordering::Relaxed),
                    now,
                )
            {
                self.end(session);
            }
        }
    }
}

/// The mark of a session whose parts are all in.
fn mark_of(st: &State) -> Result<FileMark, ApiError> {
    let done = st
        .finished
        .as_ref()
        .ok_or_else(|| ApiError::internal("upload not finished"))?;
    Ok(FileMark {
        id: hex::encode(file_id(&st.segments)),
        size: done.size,
        sha256: calimero_log::Bytes(done.sha256.to_vec()),
        segments: st.segments.iter().map(hex::encode).collect(),
        scope: None,
        content_type: st.content_type.clone(),
    })
}

/// The bytes `key` has in `unused` within the window ending `now` whose file no `held` app
/// has; the others are dropped.
fn unused_bytes(
    unused: &mut Unused,
    key: &(String, String),
    now: u64,
    held: impl Fn(&[u8; 32]) -> bool,
) -> u64 {
    let Some(spent) = unused.get_mut(key) else {
        return 0;
    };
    spent.retain(|(at, _, id)| now.saturating_sub(*at) < UNUSED_BODY_WINDOW_MS && !held(id));
    let total = spent.iter().map(|(_, bytes, _)| bytes).sum();
    if spent.is_empty() {
        let _gone = unused.remove(key);
    }
    total
}

/// The answer `key` committed, to the account that uploaded it; else the upload is unknown.
async fn replayed(g: &Group<AppMachine>, key: &str, account: &str) -> Result<Value, ApiError> {
    let found = g
        .read_strong(|m, _| {
            let up = uploaded(&m.component_replay(&Caller::System, key)?)?;
            let id: [u8; 32] = hex::decode(&up.mark.id).ok()?.try_into().ok()?;
            let by = m
                .state
                .component
                .blobs
                .records
                .get(&id)?
                .file
                .as_ref()?
                .uploader
                .clone();
            (by.as_deref() == Some(account)).then_some(up)
        })
        .await
        .map_err(|e| ApiError::unavailable(&e.to_string()))?;
    let up: Uploaded = found.ok_or_else(unknown)?;
    serde_json::to_value(up).map_err(|e| ApiError::internal(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipeline_key_uploads_within_its_files_and_bytes() {
        assert!(key_room(0, 0, MAX_KEY_UPLOAD_BYTES).is_ok());
        assert!(key_room(MAX_KEY_UPLOADS - 1, 0, 1).is_ok());
        let full = [
            key_room(MAX_KEY_UPLOADS, 0, 1),
            key_room(0, MAX_KEY_UPLOAD_BYTES, 1),
            key_room(0, 0, MAX_KEY_UPLOAD_BYTES + 1),
        ];
        for refused in full {
            assert_eq!(refused.unwrap_err().code, "KEY_UPLOAD_LIMIT");
        }
    }

    #[test]
    fn an_app_holds_four_sessions_and_a_node_thirty_two() {
        let four: Vec<(&str, u64, bool)> = vec![("a", 1, false); 4];
        assert_eq!(admit(&four[..3], "a", (1, false)), Ok(()));
        assert_eq!(admit(&four, "a", (1, false)), Err(Refused::App));
        assert_eq!(admit(&four, "b", (1, false)), Ok(()));
        let many: Vec<(&str, u64, bool)> = (0..MAX_UPLOADS_PER_NODE)
            .map(|i| (if i % 2 == 0 { "a" } else { "b" }, 1, false))
            .collect();
        let few: Vec<(&str, u64, bool)> = vec![("c", 1, false); 3];
        assert_eq!(admit(&few, "d", (1, false)), Ok(()));
        assert_eq!(admit(&many[..31], "e", (1, false)), Ok(()));
        assert_eq!(admit(&many, "e", (1, false)), Err(Refused::Node));
    }

    #[test]
    fn bodies_have_a_pool_of_their_own_beside_upload_sessions() {
        let uploads: Vec<(&str, u64, bool)> = vec![("a", 1, false); MAX_UPLOADS_PER_APP];
        assert_eq!(admit(&uploads, "a", (1, true)), Ok(()));
        let bodies: Vec<(&str, u64, bool)> = vec![("a", 1, true); MAX_BODIES_PER_APP];
        assert_eq!(admit(&bodies, "a", (1, false)), Ok(()));
        assert_eq!(admit(&bodies, "a", (1, true)), Err(Refused::App));
    }

    #[test]
    fn the_keys_of_one_account_have_one_owner() {
        assert_eq!(owner_of("acct#k1"), owner_of("acct#k2"));
        assert_eq!(owner_of("acct"), "acct");
        assert_ne!(owner_of("acct#k1"), owner_of("other#k1"));
    }

    #[test]
    fn a_leader_declares_at_most_sixteen_gib_in_flight() {
        let open = [("a", 8 << 30, false), ("b", 8 << 30, false)];
        assert_eq!(admit(&open[..1], "c", (8 << 30, false)), Ok(()));
        assert_eq!(admit(&open, "c", (1, false)), Err(Refused::InFlight));
    }

    #[test]
    fn a_session_lapses_when_idle_or_old() {
        let (idle, ttl) = (
            UPLOAD_IDLE.as_millis() as u64,
            UPLOAD_TTL.as_millis() as u64,
        );
        assert!(!lapsed(0, 0, idle - 1));
        assert!(lapsed(0, 0, idle));
        assert!(!lapsed(0, ttl - 2, ttl - 1));
        assert!(lapsed(0, ttl, ttl), "busy to the end, but six hours old");
    }

    #[test]
    fn only_the_ids_begin_mints_are_upload_ids() {
        assert!(is_upload_id(&new_upload_id()));
        for bad in [
            "",
            "..",
            "../../x",
            "a/b",
            "a%2Fb",
            &"a".repeat(UPLOAD_ID_LEN + 1),
        ] {
            assert!(!is_upload_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_peer_path_encodes_every_segment() {
        let op = UploadOp::Abort {
            upload: "../x".into(),
        };
        let (_, path, _) = op.request("app/1", "a b");
        assert_eq!(path, "internal/upload/app%2F1/a%20b/..%2Fx");
    }

    #[test]
    fn a_file_is_one_part_per_segment_and_at_least_one() {
        let part = PART_BYTES as u64;
        assert_eq!(parts_of(0), 1);
        assert_eq!(parts_of(part), 1);
        assert_eq!(parts_of(part + 1), 2);
        assert_eq!(parts_of(2 * 1024 * 1024 * 1024), 128);
    }
}

/// An upload session: its id, the size of each part (the last may be shorter), how many parts
/// and when it lapses unless a part arrives (Unix seconds).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadView {
    pub upload_id: String,
    pub part_bytes: u64,
    pub parts: usize,
    pub expires_at: u64,
}

/// An upload session's status: the file's size and the part it expects next.
#[derive(Debug, Serialize, Deserialize)]
pub struct UploadStatus {
    #[serde(flatten)]
    pub upload: UploadView,
    pub size: u64,
    pub next: usize,
}

/// A part taken: the part the session expects next.
#[derive(Debug, Serialize, Deserialize)]
pub struct PartTaken {
    pub next: usize,
}
