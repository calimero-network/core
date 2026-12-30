//! `POST /apps/{app}/export`, `POST /apps/{app}/export/{ref}` and `GET /apps/{app}/export/log`: an app's data leaving with its organization ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)).
//!
//! The whole app goes only to its owner or an admin with a passkey step-up, as one stream opened by a manifest; one file goes to any member, unless a joint account owns the organization: then either goes to the member its approvals name. No app code runs, the egress switch does not apply, and every export is a row of the export log.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::Path as FsPath;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use calimero_collections::encoding::key::{self, KeyPart};
use calimero_log::{Group, PortableRow, SteadyFile};
use calimero_sealed::file::{
    ExportManifest, ExportRef, Segment, SegmentWriter, StreamPiece, StreamRecord,
};
use futures_util::{stream, StreamExt};
use serde::Deserialize;
use serde_json::json;

use super::bytes_egress::{manager_as, overseer, BytesEgressLog};
use super::exports::{require_export_budget, spend_export};
use super::files::sealed_file;
use super::view_stream::{export_slot, pieces_of, serve_export};
use super::{
    consent, gate, holder, joint, manages_app, may_handle_files, parse_blob_id, ApiResult,
    ConfirmBody,
};
use crate::app::{rows, AppMachine};
use crate::component::blobs::{BlobRecord, EgressState, FileSeal};
use crate::component::tables::{
    JobDeliveries, JobFiles, JobPins, JobReceiptFiles, JobReceiptKeys, JobReceiptProofs,
    JobReleasing, JobRuns, JobSteps, Jobs, KeptJobs,
};
use crate::error::ApiError;
use crate::node::{off_workers, require_caught_up, Node, SHARED_HTTP_TIMEOUT};
use crate::recovery_disk::write_row;
use crate::stored;
use crate::system::cluster_version::Feature;
use crate::system::joint::{export_args, EXPORT_APP, EXPORT_FILE};
use crate::system::rows::Collection;
use crate::system::SystemCmd;
use crate::types::{now_ms, AppRecord};

const EXPORT_TMP_DIR: &str = "exports"; // under the data directory: the state segments of exports under way
const PROBE_READS: usize = 4; // files whose segments an export looks for at once
const PROBE_DEADLINE: Duration = SHARED_HTTP_TIMEOUT; // the whole search for the files' segments takes as long as one peer request may
const MAX_EXPORT_FILES: usize = 200_000; // twice the files an app may hold, for the hidden ones the snapshot lists too
const MAX_EXPORT_STATE_BYTES: u64 = 8 << 30; // the state's rows, written as plaintext segments to the data directory's disk
const EXPORT_RECHECK: Duration = Duration::from_millis(250); // how often an export asks the leader again about the file in flight
const MAX_SILENT_CHECKS: u8 = 2; // leader checks in a row an export lives through with no answer
const BUILD_DEADLINE: Duration = Duration::from_secs(600); // reading the snapshot into segments: minutes of disk work, far over its largest state

/// The apps with a whole-app export under way on this node: one at a time each.
#[derive(Default)]
pub(crate) struct AppExports(Mutex<HashSet<String>>);

/// An app's place among the exports under way, given back when the export's stream ends.
struct Running {
    node: Arc<Node>,
    app: String,
}

impl Running {
    fn take(node: &Arc<Node>, app: &str) -> Result<Self, ApiError> {
        let mut running = (node.api_limits.app_exports().0)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !running.insert(app.to_owned()) {
            return Err(ApiError::busy(
                "this app is being exported already; try again when it is done",
            ));
        }
        Ok(Self {
            node: Arc::clone(node),
            app: app.to_owned(),
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = (self.node.api_limits.app_exports().0)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _gone = running.remove(&self.app);
    }
}

/// What `POST /apps/{app}/export` and `POST /apps/{app}/export/{ref}` take: the passkey's answer
/// to the step-up, and for a joint account's export the account and who receives it.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportBody {
    /// Export as this joint account, of which the caller is a member.
    #[serde(default)]
    joint_account: Option<String>,
    /// The member who receives a joint account's export; the caller when absent.
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Whose right to an export is judged again while its stream goes on.
pub(super) struct Holder {
    app: AppRecord,
    account: String,
    whole: bool,
    owners: HashMap<String, Owner>,
    last: Option<Owner>,
    checked: Instant,
    silent: u8,
}

/// The files a segment belongs to, by id; none for a segment of the state's rows.
type Owner = Arc<[[u8; 32]]>;

/// What the leader says of a file about to leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leader {
    Yes,
    No,
    Silent,
}

/// What the leader's record of a file means for its export.
fn judge(record: Option<Option<(u64, FileSeal)>>) -> Leader {
    match record {
        None => Leader::Silent,
        Some(Some((_, seal))) if exportable(&seal) => Leader::Yes,
        Some(_) => Leader::No,
    }
}

/// Whether an export goes on after `answer`, `silent` counting the answers the leader gave none to
/// in a row.
fn tolerate(silent: &mut u8, answer: Leader) -> bool {
    match answer {
        Leader::Yes => {
            *silent = 0;
            true
        }
        Leader::No => false,
        Leader::Silent => {
            *silent += 1;
            *silent <= MAX_SILENT_CHECKS
        }
    }
}

impl Holder {
    /// A holder for `account`; `state` are the segments of the state's rows the stream sends and
    /// `files` the files (hex id and segments) it sends.
    fn new<'a>(
        app: &AppRecord,
        account: String,
        whole: bool,
        state: &[String],
        files: impl Iterator<Item = (&'a str, &'a [String])>,
    ) -> eyre::Result<Self> {
        let mut by_segment: HashMap<String, Vec<[u8; 32]>> = HashMap::new();
        for hash in state {
            by_segment.entry(hash.clone()).or_default();
        }
        for (id, segments) in files {
            let id: [u8; 32] = hex::decode(id)?
                .try_into()
                .map_err(|_| eyre::eyre!("file id {id} is not 32 bytes"))?;
            for hash in segments {
                by_segment.entry(hash.clone()).or_default().push(id);
            }
        }
        Ok(Self {
            app: app.clone(),
            account,
            whole,
            owners: by_segment
                .into_iter()
                .map(|(h, ids)| (h, ids.into()))
                .collect(),
            last: None,
            checked: Instant::now(),
            silent: 0,
        })
    }

    /// The files `segment` belongs to, none when the stream does not send it.
    fn owner_of(&self, segment: Option<&str>) -> Option<Owner> {
        self.owners.get(segment?).cloned()
    }

    /// Whether the export goes on with `segment`, the one in flight: asked of the leader again
    /// every [`EXPORT_RECHECK`], and whenever the segment's files differ from the last asked about.
    /// A segment the export does not send is never kept.
    pub(super) async fn keeps(&mut self, node: &Node, segment: Option<&str>) -> bool {
        let Some(owner) = self.owner_of(segment) else {
            return false;
        };
        if self.checked.elapsed() < EXPORT_RECHECK && self.last.as_ref() == Some(&owner) {
            return true;
        }
        self.checked = Instant::now();
        self.last = Some(owner.clone());
        self.holds(node, &owner).await
    }

    /// Whether the account still manages the app (a whole export) or handles its files (one
    /// ref), on an organization state that is caught up, and the leader still lists `files` as
    /// ones that may leave.
    async fn holds(&mut self, node: &Node, files: &[[u8; 32]]) -> bool {
        let Ok(app) = node.app_caught_up(&self.app.app_id, None).await else {
            return false;
        };
        let may = if self.whole {
            manages_app
        } else {
            may_handle_files
        };
        if !may(node, &app, Some(&self.account)) {
            return false;
        }
        for id in files {
            let answer = self.leader_says(node, id).await;
            if !tolerate(&mut self.silent, answer) {
                return false;
            }
        }
        true
    }

    async fn leader_says(&self, node: &Node, id: &[u8; 32]) -> Leader {
        judge(node.file_record_strong(&self.app, id).await)
    }
}

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps/{app}/export", post(export_app))
        .route("/apps/{app}/export/log", get(export_log))
        .route("/apps/{app}/export/{reference}", post(export_ref))
}

/// The app, the caller and its account when the caller is the owner or a member of the organization, judged once its state is caught up.
/// A non-member, a session on the app's own page, where the release's code runs, and a package key
/// get `404`.
async fn exporter(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
) -> Result<(AppRecord, String), ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    let p = gate(node, headers, &app, "__blob", false).await?;
    let Some(account) = p.caller.account().map(str::to_owned) else {
        return Err(ApiError::unauthenticated("sign in to export"));
    };
    crate::types::require_files_app(&app)?;
    require_caught_up(node.org_fresh(&app.org).await)?;
    if p.only_package().is_some() || !may_handle_files(node, &app, Some(&account)) {
        return Err(ApiError::not_found("no such app"));
    }
    Ok((app, account))
}

/// One file the app holds, streamed with its record and trailer.
async fn export_ref(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, reference)): Path<(String, String)>,
    body: Option<Json<ExportBody>>,
) -> Result<Response, ApiError> {
    let raw = parse_blob_id(&reference)?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if body.joint_account.is_some() {
        return export_ref_jointly(node, &headers, &app_id, raw, body).await;
    }
    if body.to.is_some() || body.confirm.is_some() {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "one file is exported with no approval, unless `jointAccount` exports it",
        ));
    }
    let (app, account) = exporter(&node, &headers, &app_id).await?;
    // The app's code decides what a member reads of it; this route asks no code.
    if node.sys_with_org(&app.org, |s, org| s.joint_owns(org)) {
        return Err(ApiError::forbidden(
            "a joint account owns this app's organization: its members export a file together \
             (`jointAccount`)",
        ));
    }
    let slot = export_slot(&node, &account, &app.app_id, false)?;
    spend_export(&node, &account)?;
    let (size, seal) = sealed_file(&node, &app, &raw, exportable).await?;
    stream_ref(
        &node,
        &app,
        slot,
        (raw, size, seal),
        (account.clone(), account),
    )
    .await
}

/// One file, once enough members of `body.jointAccount` approved its export to the caller.
async fn export_ref_jointly(
    node: Arc<Node>,
    headers: &HeaderMap,
    app_id: &str,
    raw: [u8; 32],
    body: ExportBody,
) -> Result<Response, ApiError> {
    let p = holder(&node, headers).await?;
    let p = joint_exporter(&node, p, body.joint_account.as_deref()).await?;
    let app = manager_as(&node, &p, app_id, "exports its files").await?;
    let account = p.account()?;
    let to = joint::receiver(&node, &p, body.to)?.unwrap_or_else(|| account.clone());
    let me = asking(&p)?;
    let slot = export_slot(&node, &me, &app.app_id, false)?;
    let file = hex::encode(raw);
    let (size, seal) = sealed_file(&node, &app, &raw, exportable).await?;
    require_export_budget(&node, &me)?;
    let args = export_args(&to, Some(&file));
    let consent = consent(&node, &p, &app.app_id, EXPORT_FILE, &args, body.confirm).await?;
    if me != to {
        return Err(joint::for_another(&consent));
    }
    spend_export(&node, &me)?;
    spend_approvals(&node, &app, (&account, &to), Some(file), consent).await?;
    stream_ref(&node, &app, slot, (raw, size, seal), (account, to)).await
}

/// `p` as the joint account it names, if any: refused before a passkey is asked for while a node
/// of the cluster could not log the export.
async fn joint_exporter(
    node: &Node,
    p: super::Principal,
    account: Option<&str>,
) -> Result<super::Principal, ApiError> {
    if account.is_some() {
        node.require_features(&[Feature::JointAccounts]).await?;
    }
    joint::as_joint(node, p, account)
}

/// The person asking: the member, when `p` is a joint account.
fn asking(p: &super::Principal) -> Result<String, ApiError> {
    p.joint_member.clone().map_or_else(|| p.account(), Ok)
}

/// Mark joint account `account`'s approvals of an export to `to` used, before any byte leaves:
/// each replica of the organization judges them, and refuses them a second time.
async fn spend_approvals(
    node: &Node,
    app: &AppRecord,
    (account, to): (&str, &str),
    reference: Option<String>,
    consent: serde_json::Value,
) -> Result<(), ApiError> {
    let _ok = node
        .sys_write(&SystemCmd::SpendJointExport {
            app_id: app.app_id.clone(),
            to: to.to_owned(),
            reference,
            actor: account.to_owned(),
            consent,
        })
        .await?;
    Ok(())
}

/// Log and stream file `raw`, by the right of `account`, to `receiver`.
async fn stream_ref(
    node: &Arc<Node>,
    app: &AppRecord,
    slot: crate::event_streams::StreamSlot,
    (raw, size, seal): ([u8; 32], u64, FileSeal),
    (account, receiver): (String, String),
) -> Result<Response, ApiError> {
    node.log_export(app, &receiver, vec![hex::encode(raw)], size, false)
        .await?;
    let record = StreamRecord {
        size,
        pieces: pieces_of(size, &seal.segments, None)?,
        manifest: None,
    };
    let id = hex::encode(raw);
    let holder = Holder::new(
        app,
        account,
        false,
        &[],
        std::iter::once((id.as_str(), &seal.segments[..])),
    )
    .map_err(|e| ApiError::internal(&e.to_string()))?;
    serve_export(node, app, slot, record, None, holder, Box::new(()))
}

/// The app's state and files at one log index, streamed with the manifest first: for the app's
/// owner or an admin with a passkey over this export, or a joint account's member once enough of
/// them approved it, never for an API key.
async fn export_app(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<ExportBody>,
) -> Result<Response, ApiError> {
    let p = holder(&node, &headers).await?;
    let p = joint_exporter(&node, p, body.joint_account.as_deref()).await?;
    let app = manager_as(&node, &p, &app_id, "exports it whole").await?;
    if p.api_key.is_some() {
        return Err(ApiError::forbidden(
            "an API key does not export a whole app",
        ));
    }
    export_whole(node, p, app, body.to, body.confirm).await
}

/// `POST /apps/{app}/export` for the consent page's principal `p` on the node's account page
/// ([`crate::account_page`]): the same judgement, step-up and stream.
pub(crate) async fn export_app_as(
    node: Arc<Node>,
    p: super::Principal,
    app_id: &str,
    confirm: Option<ConfirmBody>,
) -> Result<Response, ApiError> {
    let app = manager_as(&node, &p, app_id, "exports it whole").await?;
    export_whole(node, p, app, None, confirm).await
}

/// The whole export of `app` by `p`, its manager: the step-up, then the stream.
async fn export_whole(
    node: Arc<Node>,
    p: super::Principal,
    app: AppRecord,
    to: Option<String>,
    confirm: Option<ConfirmBody>,
) -> Result<Response, ApiError> {
    let account = p.account()?;
    let to = joint::receiver(&node, &p, to)?;
    let me = asking(&p)?;
    let running = Running::take(&node, &app.app_id)?;
    let slot = export_slot(&node, &me, &app.app_id, true)?;
    let group = level_group(&node, &app).await?;
    // The request that only asks for the step-up spends nothing, and a refused approval no token.
    if confirm.is_some() {
        require_export_budget(&node, &me)?;
    }
    let args = to
        .as_ref()
        .map_or_else(|| json!({}), |to| export_args(to, None));
    let consent = consent(&node, &p, &app.app_id, EXPORT_APP, &args, confirm).await?;
    if to.as_ref().is_some_and(|to| *to != me) {
        return Err(joint::for_another(&consent));
    }
    spend_export(&node, &me)?;
    let (record, dir) = build_manifest(&node, &app, &group).await?;
    let manifest = record.manifest.as_ref().expect("export_record sets it");
    let named = std::iter::once(manifest.state.sha256.clone())
        .chain(manifest.refs.iter().map(|r| r.id.clone()))
        .collect();
    // Last of what may refuse, so a build that fails leaves the approvals to use again.
    if let Some(to) = &to {
        spend_approvals(&node, &app, (&account, to), None, consent).await?;
    }
    node.log_export(&app, &me, named, record.size, true).await?;
    let local = dir.path().to_path_buf();
    let files = manifest
        .refs
        .iter()
        .map(|r| (r.id.as_str(), &r.segments[..]));
    let holder = Holder::new(&app, account, true, &manifest.state.segments, files)
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    serve_export(
        &node,
        &app,
        slot,
        record,
        Some(local),
        holder,
        Box::new((running, dir)),
    )
}

/// The group of `app` this node hosts, once it holds every write confirmed so far
/// ([`Node::applied_confirmed`]), else `503`.
async fn level_group(node: &Node, app: &AppRecord) -> Result<Arc<Group<AppMachine>>, ApiError> {
    let group = (node.hosted(&app.app_id))
        .filter(|g| g.id() == app.group)
        .ok_or_else(|| {
            ApiError::unavailable("this node does not host the app; ask one of its replicas")
        })?;
    if !node.applied_confirmed(&group, &app.app_id).await {
        return Err(ApiError::new(
            503,
            crate::node::NOT_CAUGHT_UP,
            "this replica could not show that it holds all of the app's writes; try again, or ask \
             another of its replicas",
        ));
    }
    Ok(group)
}

/// What building a whole export may take: files listed, bytes of state and time.
struct BuildLimits {
    files: usize,
    state_bytes: u64,
    time: Duration,
}

/// The limit a whole export's build went past.
#[derive(Debug, thiserror::Error)]
enum TooLarge {
    #[error("it holds more than {MAX_EXPORT_FILES} files")]
    Files,
    #[error("its state is larger than {} GiB", MAX_EXPORT_STATE_BYTES >> 30)]
    State,
    #[error("reading its state took longer than {} s", BUILD_DEADLINE.as_secs())]
    Time,
}

/// The record that opens `app`'s whole export, read from its latest snapshot of `group`, and the
/// directory holding the state's segments.
async fn build_manifest(
    node: &Node,
    app: &AppRecord,
    group: &Group<AppMachine>,
) -> Result<(StreamRecord, tempfile::TempDir), ApiError> {
    let (index, snapshot_id, file) = node
        .app_snapshot(group)
        .await
        .map_err(|e| ApiError::internal(&format!("the app's state was not read: {e}")))?
        .ok_or_else(|| ApiError::unavailable("the app's group has no snapshot yet"))?;
    let parent = node.config.data_dir.join(EXPORT_TMP_DIR);
    let (key, group_id) = (*node.cluster_key(), group.id());
    let limits = tuned!(
        node,
        EXPORT_BUILD,
        (MAX_EXPORT_FILES, MAX_EXPORT_STATE_BYTES, BUILD_DEADLINE)
    );
    let limits = BuildLimits {
        files: limits.0,
        state_bytes: limits.1,
        time: limits.2,
    };
    let (dir, collected) = off_workers(|| {
        std::fs::create_dir_all(&parent)?;
        let dir = tempfile::Builder::new()
            .prefix("export-")
            .tempdir_in(&parent)?;
        let source = Snapshot {
            key: &key,
            group: group_id,
            id: &snapshot_id,
            file: &file,
        };
        let collected = collect(&source, dir.path(), &limits)?;
        Ok::<_, eyre::Report>((dir, collected))
    })
    .map_err(|e| match e.downcast_ref::<TooLarge>() {
        Some(over) => ApiError::new(
            413,
            "TOO_LARGE",
            &format!("the app is too large to export whole: {over}"),
        ),
        None => ApiError::internal(&format!("the app's state was not read: {e:#}")),
    })?;
    drop(file);
    let (refs, missing) = reachable(node, app, collected.files).await;
    let manifest = ExportManifest {
        app: app.app_id.clone(),
        index,
        at_ms: now_ms(),
        state: collected.state,
        refs,
        complete: missing.is_empty(),
        missing,
    };
    let record = export_record(manifest)
        .map_err(|e| ApiError::internal(&format!("the app's state was not read: {e:#}")))?;
    Ok((record, dir))
}

/// The export log, for the app's owner and admins and each member of a joint account that is one:
/// who exported, the whole app or which files, and how many bytes.
async fn export_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<super::PageQuery>,
) -> ApiResult<Json<BytesEgressLog>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let (_p, app) = overseer(&node, &headers, &app_id, "reads its export log").await?;
    let EgressState {
        export_rows,
        export_totals,
        ..
    } = node.bytes_egress_strong(&app, true).await?;
    Ok(Json(BytesEgressLog::page(
        export_rows,
        export_totals,
        after.as_deref(),
        limit,
    )))
}

/// Clears the plaintext state segments exports under way left in `data_dir`: nothing runs yet.
pub(crate) fn clear_leftovers(data_dir: &FsPath) {
    let _gone = std::fs::remove_dir_all(data_dir.join(EXPORT_TMP_DIR));
}

/// The files of `files` whose segments are all stored here or fetched from a replica within [`PROBE_DEADLINE`], and the ids of the rest, which an export lists as missing.
async fn reachable(
    node: &Node,
    app: &AppRecord,
    files: Vec<ExportRef>,
) -> (Vec<ExportRef>, Vec<String>) {
    let peers = node.other_replicas(app);
    let peers = &peers;
    let deadline = tokio::time::Instant::now() + tuned!(node, EXPORT_PROBE, PROBE_DEADLINE);
    let mut found = vec![false; files.len()];
    {
        let lists: Vec<Vec<String>> = files.iter().map(|f| f.segments.clone()).collect();
        let mut probes = stream::iter(lists.into_iter().enumerate())
            .map(|(i, segments)| async move {
                for hash in &segments {
                    let local = off_workers(|| node.engine.has_segment(hash)).unwrap_or(false);
                    if !local && node.segment_from(hash, peers).await.is_err() {
                        return (i, false);
                    }
                }
                (i, true)
            })
            .buffer_unordered(PROBE_READS);
        while let Ok(Some((i, ok))) = tokio::time::timeout_at(deadline, probes.next()).await {
            found[i] = ok;
        }
    }
    let (mut refs, mut missing) = (Vec::new(), Vec::new());
    for (file, found) in files.into_iter().zip(found) {
        if found {
            refs.push(file);
        } else {
            missing.push(file.id);
        }
    }
    (refs, missing)
}

/// A snapshot file of an app's group and what opens it.
struct Snapshot<'a> {
    key: &'a [u8; 32],
    group: u64,
    id: &'a str,
    file: &'a FsPath,
}

/// The state's segments, in the directory `collect` was given, as a file; the files the
/// snapshot lists.
struct Collected {
    state: ExportRef,
    files: Vec<ExportRef>,
}

/// What an export does with a row of the app's state.
pub(crate) enum Row {
    Skip,
    State,
    File(ExportRef),
}

/// Whether a file's bytes may leave in an export: a run's log and a file a run holds do not.
pub(super) fn exportable(f: &FileSeal) -> bool {
    !f.log && f.leaves()
}

/// Secrets and what a job's runner wrote never leave; a file that may not leave,
/// with its record, is not exported.
pub(crate) fn classify(row: &PortableRow) -> eyre::Result<Row> {
    let PortableRow::Hidden { tag, key, value } = row else {
        return Ok(Row::State);
    };
    if *tag == rows::CSECRET {
        return Ok(Row::Skip);
    }
    if *tag == rows::TABLES {
        return Ok(if jobs_row(key) { Row::Skip } else { Row::State });
    }
    if *tag != rows::CBLOB || key.len() != 32 {
        return Ok(Row::State);
    }
    let record = stored::read::<BlobRecord>(value)
        .map_err(|e| eyre::eyre!("blob record {} does not read: {e}", hex::encode(key)))?;
    Ok(match record.file {
        f if !exportable(&f) => Row::Skip,
        f => Row::File(ExportRef {
            id: hex::encode(key),
            size: record.size,
            sha256: hex::encode(&f.sha256.0),
            content_type: f.content_type,
            segments: f.segments,
        }),
    })
}

/// Whether a table row is a job's record, pin, delivery, run, file or receipt record: the runner writes their steps,
/// names, reasons and results.
fn jobs_row(key: &[u8]) -> bool {
    let parts = key::decode(key).unwrap_or_default();
    let tables = [
        Jobs::NAME,
        JobPins::NAME,
        JobSteps::NAME,
        JobDeliveries::NAME,
        JobFiles::NAME,
        JobReceiptFiles::NAME,
        JobReceiptProofs::NAME,
        JobReceiptKeys::NAME,
        JobRuns::NAME,
        JobReleasing::NAME,
        KeptJobs::NAME,
    ];
    matches!(parts.first(), Some(KeyPart::Str(table)) if tables.contains(&table.as_str()))
}

/// Reads the snapshot once: its state rows go to segment files in `dir`, its files are listed,
/// all within `limits`.
fn collect(snapshot: &Snapshot<'_>, dir: &FsPath, limits: &BuildLimits) -> eyre::Result<Collected> {
    let store =
        |s: &Segment| SteadyFile::create(dir.join(hex::encode(s.hash)))?.write_all(&s.bytes);
    let mut writer = SegmentWriter::new();
    let mut files = BTreeMap::new();
    let (started, mut written) = (Instant::now(), 0_u64);
    calimero_log::read_snapshot_rows(
        snapshot.key,
        snapshot.group,
        snapshot.id,
        std::fs::File::open(snapshot.file)?,
        |row| {
            match classify(&row)? {
                Row::Skip => return Ok(()),
                Row::State => {}
                Row::File(f) => {
                    let _old = files.insert(f.id.clone(), f);
                }
            }
            write_row(
                &mut |bytes| {
                    written = written.saturating_add(bytes.len() as u64);
                    writer.write(bytes)?.iter().try_for_each(store)?;
                    Ok(())
                },
                &row,
            )?;
            if files.len() > limits.files {
                return Err(TooLarge::Files.into());
            }
            if written > limits.state_bytes {
                return Err(TooLarge::State.into());
            }
            if started.elapsed() >= limits.time {
                return Err(TooLarge::Time.into());
            }
            Ok(())
        },
    )?;
    let done = writer.finish()?;
    store(&done.last)?;
    let state = ExportRef {
        id: hex::encode(done.id),
        size: done.size,
        sha256: hex::encode(done.sha256),
        content_type: None,
        segments: done.segments.iter().map(hex::encode).collect(),
    };
    Ok(Collected {
        state,
        files: files.into_values().collect(),
    })
}

/// The record that opens the export: its manifest and the pieces of the state, then of each file.
fn export_record(manifest: ExportManifest) -> eyre::Result<StreamRecord> {
    let parts = || std::iter::once(&manifest.state).chain(&manifest.refs);
    let mut pieces: Vec<StreamPiece> = Vec::new();
    for part in parts() {
        pieces.extend(calimero_sealed::file::pieces_of(
            part.size,
            &part.segments,
            None,
        )?);
    }
    let size = parts().map(|r| r.size).sum();
    Ok(StreamRecord {
        size,
        pieces,
        manifest: Some(manifest),
    })
}

#[cfg(test)]
mod tests;
