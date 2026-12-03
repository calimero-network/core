//! `POST /apps/{app}/export` and `POST /apps/{app}/export/{ref}`: an app's data leaving with its
//! organization, whatever the app's code does
//! ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)).
//!
//! The owner and the organization's members export the app's state and every file it holds; no
//! app code runs and the egress switch does not apply. The whole-app export is one stream of the
//! views' framing ([`super::view_stream`]) whose record carries a manifest: the state as the
//! snapshot at one log index holds it (every row but the secrets and the run scopes), then each
//! file whose bytes may leave, as that snapshot lists it.

use std::collections::{BTreeMap, HashSet};
use std::path::Path as FsPath;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use calimero_log::PortableRow;
use calimero_sealed::file::{
    ExportManifest, ExportRef, Segment, SegmentWriter, StreamPiece, StreamRecord,
};

use super::exports::spend_export;
use super::view_stream::{pieces_of, record_of, serve, serve_export, slot};
use super::{gate, may_handle_files, parse_blob_id};
use crate::app::rows;
use crate::component::blobs::BlobRecord;
use crate::error::ApiError;
use crate::node::{off_workers, require_caught_up, Node};
use crate::recovery_disk::write_row;
use crate::types::{AppRecord, Executor};

const EXPORT_TMP_DIR: &str = "exports"; // under the data directory: the state segments of exports under way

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
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _gone = running.remove(&self.app);
    }
}

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps/{app}/export", post(export_app))
        .route("/apps/{app}/export/{reference}", post(export_ref))
}

/// The app and the caller's account when it is the owner's or one of the organization's
/// members, judged after the organization's state is caught up; a non-member gets `404`.
async fn exporter(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
) -> Result<(AppRecord, crate::types::Caller, String), ApiError> {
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
    if !node.sys(|s| may_handle_files(s, &app, Some(&account))) {
        return Err(ApiError::not_found("no such app"));
    }
    Ok((app, p.caller, account))
}

/// One file the app holds, streamed with its record and trailer.
async fn export_ref(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, reference)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let raw = parse_blob_id(&reference)?;
    let (app, caller, account) = exporter(&node, &headers, &app_id).await?;
    spend_export(&node, &account)?;
    let (size, _seal) = record_of(&node, &app, &reference).await?;
    node.log_export(&app, &account, vec![hex::encode(raw)], size)
        .await?;
    serve(&node, &app, &caller, &[(reference, None)], false).await
}

/// The app's state and files at one log index, streamed with the manifest first.
async fn export_app(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> Result<Response, ApiError> {
    let (app, _caller, account) = exporter(&node, &headers, &app_id).await?;
    spend_export(&node, &account)?;
    let running = Running::take(&node, &app.app_id)?;
    let slot = slot(&node, Some(&account), &app.app_id)?;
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
    let (key, group_id, app_name) = (*node.cluster_key(), group.id(), app.app_id.clone());
    let (dir, record) = off_workers(|| {
        std::fs::create_dir_all(&parent)?;
        let dir = tempfile::Builder::new()
            .prefix("export-")
            .tempdir_in(&parent)?;
        let at_ms = crate::types::now_ms();
        let source = Snapshot {
            key: &key,
            group: group_id,
            id: &snapshot_id,
            file: &file,
        };
        let record = collect(&source, dir.path(), &app_name, index, at_ms)?;
        Ok::<_, eyre::Report>((dir, record))
    })
    .map_err(|e| ApiError::internal(&format!("the app's state was not read: {e:#}")))?;
    let manifest = record.manifest.as_ref().expect("collect sets the manifest");
    let named = std::iter::once(manifest.state.sha256.clone())
        .chain(manifest.refs.iter().map(|r| r.id.clone()))
        .collect();
    node.log_export(&app, &account, named, record.size).await?;
    let local = dir.path().to_path_buf();
    serve_export(&node, &app, slot, record, local, Box::new((running, dir)))
}

/// A snapshot file of an app's group and what opens it.
struct Snapshot<'a> {
    key: &'a [u8; 32],
    group: u64,
    id: &'a str,
    file: &'a FsPath,
}

/// What an export does with a row of the app's state.
enum Row {
    Skip,
    State,
    File(ExportRef),
}

/// Secrets and run scopes never leave; a file no pipeline run lets out, a run's log and a
/// run-scoped file (no backup holds one) are not exported, with their records.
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
    let record = crate::stored::read::<BlobRecord>(value)
        .map_err(|e| eyre::eyre!("blob record {} does not read: {e}", hex::encode(key)))?;
    Ok(match record.file {
        None => Row::State,
        Some(f) if f.log || !f.leaves() || f.scope.is_some() => Row::Skip,
        Some(f) => Row::File(ExportRef {
            id: hex::encode(key),
            size: record.size,
            sha256: hex::encode(&f.sha256.0),
            content_type: f.content_type,
            segments: f.segments,
        }),
    })
}

/// Reads the snapshot once: its state rows go to segment files in `dir` and its files to the
/// manifest, and the record names the state's pieces, then each file's.
fn collect(
    snapshot: &Snapshot<'_>,
    dir: &FsPath,
    app: &str,
    index: u64,
    at_ms: u64,
) -> eyre::Result<StreamRecord> {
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
    let refs: Vec<ExportRef> = files.into_values().collect();
    let mut pieces: Vec<StreamPiece> = Vec::new();
    for part in std::iter::once(&state).chain(&refs) {
        if part.size > 0 {
            pieces.extend(
                pieces_of(part.size, &part.segments, None)
                    .map_err(|e| eyre::eyre!("a file's record does not fit its size: {e:?}"))?,
            );
        }
    }
    let size = std::iter::once(&state)
        .chain(&refs)
        .map(|r| r.size)
        .sum::<u64>();
    Ok(StreamRecord {
        size,
        pieces,
        manifest: Some(ExportManifest {
            app: app.to_owned(),
            index,
            at_ms,
            state,
            refs,
        }),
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
            value: crate::stored::row(&record).unwrap(),
        }
    }

    fn kind(row: &PortableRow) -> &'static str {
        match classify(row).unwrap() {
            Row::Skip => "skip",
            Row::State => "state",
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
    fn a_blob_record_that_does_not_read_fails_the_export() {
        let row = PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![7; 32],
            value: b"not a record".to_vec(),
        };
        assert!(classify(&row).is_err());
    }
}
