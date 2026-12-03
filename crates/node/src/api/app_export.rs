//! `POST /apps/{app}/export`, `POST /apps/{app}/export/{ref}` and `GET /apps/{app}/export/log`:
//! an app's data leaving with its organization, whatever the app's code does
//! ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)).
//!
//! The app's owner or an organization admin, with a passkey step-up and never through an API
//! key, exports the whole app: one stream of the views' framing ([`super::view_stream`]) whose
//! record carries a manifest, the state as the snapshot at one log index holds it (every row
//! but the secrets and the run scopes), then each file whose bytes may leave. The owner and the
//! organization's members export one file, held to the files routes' reach rules. No app code
//! runs and the egress switch does not apply; every export is a row of the export log.

use std::collections::{BTreeMap, HashSet};
use std::path::Path as FsPath;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use calimero_log::PortableRow;
use calimero_sealed::file::{
    ExportManifest, ExportRef, Segment, SegmentWriter, StreamPiece, StreamRecord,
};
use futures_util::{stream, StreamExt};
use serde::Deserialize;
use serde_json::json;

use super::bytes_egress::{manager, BytesEgressLog};
use super::exports::spend_export;
use super::files::reach_file;
use super::view_stream::{export_slot, pieces_of, record_of, serve_export};
use super::{
    consent, gate, manages_app, may_handle_files, parse_blob_id, ApiResult, ConfirmBody, Principal,
};
use crate::app::rows;
use crate::component::blobs::{BlobRecord, EgressState, FileSeal};
use crate::error::ApiError;
use crate::node::{off_workers, require_caught_up, Node, SHARED_HTTP_TIMEOUT};
use crate::recovery_disk::write_row;
use crate::stored;
use crate::types::{now_ms, AppRecord, Executor};

const EXPORT_TMP_DIR: &str = "exports"; // under the data directory: the state segments of exports under way
const EXPORT_METHOD: &str = "__export"; // the step-up's method: signed with the app, so no other approval opens an export
const PROBE_READS: usize = 4; // files whose segments an export looks for at once
const PROBE_DEADLINE: Duration = SHARED_HTTP_TIMEOUT; // the whole search for the files' segments takes as long as one peer request may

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

/// What `POST /apps/{app}/export` takes: the passkey's answer to its step-up.
#[derive(Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema), schema(as = AppExportBody))]
#[serde(deny_unknown_fields)]
pub struct ExportBody {
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    confirm: Option<ConfirmBody>,
}

/// Whose right to an export is judged again while its stream goes on.
pub(super) struct Holder {
    app: AppRecord,
    account: String,
    whole: bool,
}

impl Holder {
    /// Whether the account still manages the app (a whole export) or handles its files (one
    /// ref), on an organization state that is caught up.
    pub(super) async fn holds(&self, node: &Node) -> bool {
        node.org_fresh_from(None, &self.app.org).await
            && if self.whole {
                manages_app(node, &self.app, Some(&self.account))
            } else {
                may_handle_files(node, &self.app, Some(&self.account))
            }
    }
}

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps/{app}/export", post(export_app))
        .route("/apps/{app}/export/log", get(export_log))
        .route("/apps/{app}/export/{reference}", post(export_ref))
}

/// The app, the caller and its account when the caller is the owner's or one of the
/// organization's members, judged after the organization's state is caught up; a non-member
/// gets `404`, as does a session on the app's own page, where the release's code runs.
async fn exporter(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
) -> Result<(AppRecord, Principal, String), ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    let p = gate(node, headers, &app, "__blob", false).await?;
    let Some(account) = p.caller.account().map(str::to_owned) else {
        return Err(ApiError::unauthenticated("sign in to export"));
    };
    if app.executor != Executor::Component {
        return Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "only a component app holds files",
        ));
    }
    require_caught_up(node.org_fresh(&app.org).await)?;
    if p.bound_app().is_some() || !may_handle_files(node, &app, Some(&account)) {
        return Err(ApiError::not_found("no such app"));
    }
    Ok((app, p, account))
}

/// One file the app holds, streamed with its record and trailer: a pipeline key reaches only
/// its pipelines' files, as on the files routes.
async fn export_ref(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, reference)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let raw = parse_blob_id(&reference)?;
    let (app, p, account) = exporter(&node, &headers, &app_id).await?;
    reach_file(&node, &app, &p, &raw).await?;
    let slot = export_slot(&node, &account, &app.app_id)?;
    spend_export(&node, &account)?;
    let (size, seal) = record_of(&node, &app, &reference).await?;
    if !exportable(&seal) {
        return Err(ApiError::not_found("no such file in this app"));
    }
    node.log_export(&app, &account, vec![hex::encode(raw)], size)
        .await?;
    let pieces = if size > 0 {
        pieces_of(size, &seal.segments, None)?
    } else {
        Vec::new()
    };
    let record = StreamRecord {
        size,
        pieces,
        manifest: None,
    };
    let holder = Holder {
        app: app.clone(),
        account,
        whole: false,
    };
    serve_export(&node, &app, slot, record, None, holder, Box::new(()))
}

/// The app's state and files at one log index, streamed with the manifest first: for the app's
/// owner or an admin with a passkey over this export, never for an API key.
async fn export_app(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<ExportBody>,
) -> Result<Response, ApiError> {
    let (p, app) = manager(&node, &headers, &app_id, "exports it whole").await?;
    if p.api_key.is_some() {
        return Err(ApiError::forbidden(
            "an API key does not export a whole app",
        ));
    }
    let account = p.account()?;
    let running = Running::take(&node, &app.app_id)?;
    let slot = export_slot(&node, &account, &app.app_id)?;
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        EXPORT_METHOD,
        &json!({}),
        body.confirm,
    )
    .await?;
    spend_export(&node, &account)?;
    let group = node
        .hosted(&app.app_id)
        .filter(|g| g.id() == app.group)
        .ok_or_else(|| {
            ApiError::unavailable("this node does not host the app; ask one of its replicas")
        })?;
    let (index, snapshot_id, file) = node
        .fresh_snapshot(&group)
        .await
        .map_err(|e| ApiError::internal(&format!("the app's state was not read: {e}")))?
        .ok_or_else(|| ApiError::unavailable("the app's group has no snapshot yet"))?;
    let parent = node.config.data_dir.join(EXPORT_TMP_DIR);
    let (key, group_id) = (*node.cluster_key(), group.id());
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
        let collected = collect(&source, dir.path())?;
        Ok::<_, eyre::Report>((dir, collected))
    })
    .map_err(|e| ApiError::internal(&format!("the app's state was not read: {e:#}")))?;
    let (refs, missing) = reachable(&node, &app, collected.files).await;
    let manifest = ExportManifest {
        app: app.app_id.clone(),
        index,
        at_ms: now_ms(),
        state: collected.state,
        refs,
        complete: missing.is_empty() && collected.plain_blobs.is_empty(),
        missing,
        plain_blobs: collected.plain_blobs,
    };
    let record = export_record(manifest)
        .map_err(|e| ApiError::internal(&format!("the app's state was not read: {e:#}")))?;
    let manifest = record.manifest.as_ref().expect("export_record sets it");
    let named = std::iter::once(manifest.state.sha256.clone())
        .chain(manifest.refs.iter().map(|r| r.id.clone()))
        .collect();
    node.log_export(&app, &account, named, record.size).await?;
    let local = dir.path().to_path_buf();
    let holder = Holder {
        app: app.clone(),
        account,
        whole: true,
    };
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

/// The export log, for the app's owner and admins: who exported, the whole app or which files,
/// and how many bytes.
async fn export_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BytesEgressLog>> {
    let (_p, app) = manager(&node, &headers, &app_id, "reads its export log").await?;
    let EgressState {
        export_rows,
        export_totals,
        ..
    } = node.bytes_egress_strong(&app, true).await?;
    Ok(Json(BytesEgressLog {
        rows: export_rows,
        totals: export_totals,
    }))
}

/// Clears the plaintext state segments exports under way left in `data_dir`: nothing runs yet.
pub(crate) fn clear_leftovers(data_dir: &FsPath) {
    let _gone = std::fs::remove_dir_all(data_dir.join(EXPORT_TMP_DIR));
}

/// How long the search for an export's files' segments may take.
fn probe_deadline(node: &Node) -> Duration {
    #[cfg(feature = "testing")]
    if let Some(deadline) = crate::testing::export_probe_deadline_override(&node.config.data_dir) {
        return deadline;
    }
    let _ = node;
    PROBE_DEADLINE
}

/// The files of `files` whose every segment is stored here or a replica gives (and this node
/// keeps) within [`PROBE_DEADLINE`], and the ids of those not: an export lists the second kind
/// as missing.
async fn reachable(
    node: &Node,
    app: &AppRecord,
    files: Vec<ExportRef>,
) -> (Vec<ExportRef>, Vec<String>) {
    let peers = node.other_replicas(app);
    let peers = &peers;
    let deadline = tokio::time::Instant::now() + probe_deadline(node);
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
/// snapshot lists; the plain blobs it holds records of.
struct Collected {
    state: ExportRef,
    files: Vec<ExportRef>,
    plain_blobs: Vec<String>,
}

/// What an export does with a row of the app's state.
enum Row {
    Skip,
    State,
    PlainBlob(String),
    File(ExportRef),
}

/// Whether a file's bytes may leave in an export: a run's log, a file no pipeline run lets out
/// and a run-scoped file (no backup holds one) do not.
pub(super) fn exportable(f: &FileSeal) -> bool {
    !f.log && f.leaves() && f.scope.is_none()
}

/// Secrets and run scopes never leave; a file that may not leave, with its record, is not
/// exported; a plain blob keeps its record in the state and its bytes stay behind.
fn classify(row: &PortableRow) -> eyre::Result<Row> {
    let PortableRow::Hidden { tag, key, value } = row else {
        return Ok(Row::State);
    };
    if *tag == rows::CSECRET || *tag == rows::CRUNSCOPE {
        return Ok(Row::Skip);
    }
    if *tag != rows::CBLOB || key.len() != 32 {
        return Ok(Row::State);
    }
    let record = stored::read::<BlobRecord>(value)
        .map_err(|e| eyre::eyre!("blob record {} does not read: {e}", hex::encode(key)))?;
    Ok(match record.file {
        None => Row::PlainBlob(hex::encode(key)),
        Some(f) if !exportable(&f) => Row::Skip,
        Some(f) => Row::File(ExportRef {
            id: hex::encode(key),
            size: record.size,
            sha256: hex::encode(&f.sha256.0),
            content_type: f.content_type,
            segments: f.segments,
        }),
    })
}

/// Reads the snapshot once: its state rows go to segment files in `dir`, its files and plain
/// blobs are listed.
fn collect(snapshot: &Snapshot<'_>, dir: &FsPath) -> eyre::Result<Collected> {
    let store = |s: &Segment| std::fs::write(dir.join(hex::encode(s.hash)), &s.bytes);
    let mut writer = SegmentWriter::new();
    let mut files = BTreeMap::new();
    let mut plain_blobs = Vec::new();
    calimero_log::read_snapshot_rows(
        snapshot.key,
        snapshot.group,
        snapshot.id,
        snapshot.file,
        |row| {
            match classify(&row)? {
                Row::Skip => return Ok(()),
                Row::State => {}
                Row::PlainBlob(id) => plain_blobs.push(id),
                Row::File(f) => {
                    let _old = files.insert(f.id.clone(), f);
                }
            }
            write_row(
                &mut |bytes| {
                    writer.write(bytes)?.iter().try_for_each(store)?;
                    Ok(())
                },
                &row,
            )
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
        plain_blobs,
    })
}

/// The record that opens the export: its manifest and the pieces of the state, then of each file.
fn export_record(manifest: ExportManifest) -> eyre::Result<StreamRecord> {
    let parts = || std::iter::once(&manifest.state).chain(&manifest.refs);
    let mut pieces: Vec<StreamPiece> = Vec::new();
    for part in parts().filter(|p| p.size > 0) {
        pieces.extend(
            pieces_of(part.size, &part.segments, None)
                .map_err(|e| eyre::eyre!("a file's record does not fit its size: {e:?}"))?,
        );
    }
    let size = parts().map(|r| r.size).sum();
    Ok(StreamRecord {
        size,
        pieces,
        manifest: Some(manifest),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn blob_row(seal: serde_json::Value) -> PortableRow {
        let file = serde_json::from_value(seal).unwrap();
        let record = BlobRecord {
            size: 5,
            mime: String::new(),
            refs: 1,
            idle_since_ms: 0,
            file: Some(file),
            charged: false,
            epoch: 0,
            metered: false,
        };
        PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![7; 32],
            value: stored::row(&record).unwrap(),
        }
    }

    fn kind(row: &PortableRow) -> &'static str {
        match classify(row).unwrap() {
            Row::Skip => "skip",
            Row::State => "state",
            Row::PlainBlob(_) => "plain",
            Row::File(_) => "file",
        }
    }

    #[test]
    fn secrets_and_run_scopes_never_leave_and_other_rows_are_state() {
        let hidden = |tag| PortableRow::Hidden {
            tag,
            key: b"k".to_vec(),
            value: b"v".to_vec(),
        };
        assert_eq!(kind(&hidden(rows::CSECRET)), "skip");
        assert_eq!(kind(&hidden(rows::CRUNSCOPE)), "skip");
        assert_eq!(kind(&hidden(rows::CKV)), "state");
        let plain = PortableRow::Plain {
            key: b"k".to_vec(),
            value: b"v".to_vec(),
        };
        assert_eq!(kind(&plain), "state");
    }

    #[test]
    fn a_file_that_may_leave_is_exported_and_a_log_a_held_or_a_scoped_one_is_not() {
        let seal = |extra: serde_json::Value| {
            let mut seal = json!({ "sha256": "", "segments": ["aa"] });
            seal.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            blob_row(seal)
        };
        assert_eq!(kind(&seal(json!({}))), "file");
        assert_eq!(kind(&seal(json!({ "log": true }))), "skip");
        assert_eq!(kind(&seal(json!({ "held": true }))), "skip");
        assert_eq!(kind(&seal(json!({ "held": true, "finalRefs": 1 }))), "file");
        assert_eq!(kind(&seal(json!({ "scope": "run" }))), "skip");
    }

    #[test]
    fn a_plain_blob_is_listed_with_its_record_kept_in_the_state() {
        let record = BlobRecord {
            size: 5,
            mime: String::new(),
            refs: 1,
            idle_since_ms: 0,
            file: None,
            charged: false,
            epoch: 0,
            metered: false,
        };
        let row = PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![7; 32],
            value: stored::row(&record).unwrap(),
        };
        assert_eq!(kind(&row), "plain");
    }

    #[test]
    fn a_blob_record_that_does_not_read_fails_the_export() {
        let row = PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![7; 32],
            value: b"not a record".to_vec(),
        };
        assert!(classify(&row).is_err());
    }
}
