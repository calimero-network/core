//! `POST /apps/{app}/export`, `POST /apps/{app}/export/{ref}` and `GET /apps/{app}/export/log`: an app's data leaving with its organization ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)).
//!
//! The whole app goes only to its owner or an admin with a passkey step-up, as one stream opened by a manifest; one file goes to any member. No app code runs, the egress switch does not apply, and every export is a row of the export log.

use std::collections::{BTreeMap, HashSet};
use std::path::Path as FsPath;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use calimero_collections::encoding::key::{self, KeyPart};
use calimero_log::PortableRow;
use calimero_sealed::file::{
    ExportManifest, ExportRef, Segment, SegmentWriter, StreamPiece, StreamRecord,
};
use futures_util::{stream, StreamExt};
use serde::Deserialize;
use serde_json::json;

use super::bytes_egress::{manager, BytesEgressLog};
use super::exports::spend_export;
use super::files::{reach_file, sealed_file};
use super::view_stream::{export_slot, pieces_of, serve_export};
use super::{
    consent, gate, manages_app, may_handle_files, parse_blob_id, ApiResult, ConfirmBody, Principal,
};
use crate::app::rows;
use crate::component::blobs::{BlobRecord, EgressState, FileSeal};
use crate::component::tables::{JobDeliveries, JobPins, JobSteps, Jobs, Runs};
use crate::error::ApiError;
use crate::node::{off_workers, require_caught_up, Node, SHARED_HTTP_TIMEOUT};
use crate::recovery_disk::write_row;
use crate::stored;
use crate::system::rows::{Collection, Row as TableRow};
use crate::types::{now_ms, AppRecord};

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

/// The app, the caller and its account when the caller is the owner or a member of the organization, judged once its state is caught up.
/// A non-member and a session on the app's own page, where the release's code runs, get `404`.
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
    crate::types::require_files_app(&app)?;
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
    let (size, seal) = sealed_file(&node, &app, &raw, exportable).await?;
    node.log_export(&app, &account, vec![hex::encode(raw)], size)
        .await?;
    let record = StreamRecord {
        size,
        pieces: pieces_of(size, &seal.segments, None)?,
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
    let (record, dir) = build_manifest(&node, &app).await?;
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

/// The record that opens `app`'s whole export, read from its latest snapshot, and the directory
/// holding the state's segments.
async fn build_manifest(
    node: &Node,
    app: &AppRecord,
) -> Result<(StreamRecord, tempfile::TempDir), ApiError> {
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

/// Whether a file's bytes may leave in an export: a run's log, a file no pipeline run lets out
/// and a run-scoped file (no backup holds one) do not.
pub(super) fn exportable(f: &FileSeal) -> bool {
    !f.log && f.leaves() && f.scope.is_none()
}

/// Secrets, run scopes and what a job's runner wrote never leave; a file that may not leave,
/// with its record, is not exported.
pub(crate) fn classify(row: &PortableRow) -> eyre::Result<Row> {
    let PortableRow::Hidden { tag, key, value } = row else {
        return Ok(Row::State);
    };
    if *tag == rows::CSECRET || *tag == rows::CRUNSCOPE {
        return Ok(Row::Skip);
    }
    if *tag == rows::TABLES {
        return Ok(if jobs_row(key, value)? {
            Row::Skip
        } else {
            Row::State
        });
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

/// Whether a table row is a job's record, pin, delivery or run: the runner writes their steps,
/// names, reasons and results.
fn jobs_row(key: &[u8], value: &[u8]) -> eyre::Result<bool> {
    let parts = key::decode(key).unwrap_or_default();
    Ok(match parts.as_slice() {
        [KeyPart::Str(table), ..]
            if [
                Jobs::NAME,
                JobPins::NAME,
                JobSteps::NAME,
                JobDeliveries::NAME,
            ]
            .contains(&table.as_str()) =>
        {
            true
        }
        [KeyPart::Str(table), KeyPart::Str(kind), ..] if table == Runs::NAME && kind == "r" => {
            let run: TableRow<Runs> = calimero_collections::encoding::value::from_slice(value)
                .map_err(|e| eyre::eyre!("a run record does not read: {e}"))?;
            run.value.job.is_some()
        }
        _ => false,
    })
}

/// Reads the snapshot once: its state rows go to segment files in `dir`, its files are listed.
fn collect(snapshot: &Snapshot<'_>, dir: &FsPath) -> eyre::Result<Collected> {
    let store = |s: &Segment| std::fs::write(dir.join(hex::encode(s.hash)), &s.bytes);
    let mut writer = SegmentWriter::new();
    let mut files = BTreeMap::new();
    calimero_log::read_snapshot_rows(
        snapshot.key,
        snapshot.group,
        snapshot.id,
        snapshot.file,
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
