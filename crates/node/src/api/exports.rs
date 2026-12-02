//! `POST /apps/{app}/files/{id}/export` and `GET /apps/{app}/files/{id}/segments/{k}`: taking a
//! sealed file out of the node as ciphertext plus its data key wrapped to a key the requester
//! holds. The node never answers plaintext, nor a key in the clear.
//!
//! The owner and the organization's members export any file; anyone else only with an export
//! grant one of the app's runs made for them (`?grant=`,
//! [Export grants](https://calimero-network.github.io/core/protocol/blobs/#export-grants)).
//! `POST /apps/{app}/pipeline-runs/{run}/export` does so for every file a run made.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::Json;
use calimero_sealed::server::LowOrder;
use calimero_sealed::wrap::{wrap_export, ExportWrap};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use super::files::{files_gate_p, reach_file, reach_segment};
use super::pipeline_receipt::ended_run;
use super::pipelines::component_app;
use super::{gate, may_handle_files, parse_blob_id, ApiResult};
use crate::component::StepState;
use crate::error::ApiError;
use crate::files::{export_grant_holds, unwrap_key};
use crate::node::Node;
use crate::system::cluster_version::Feature;
use crate::types::{AppRecord, Caller, Executor};

const MAX_EXPORTS_PER_MINUTE: f64 = 30.0; // exports one account may ask of one node per minute
const MAX_GRANT_EXPORTS_PER_MINUTE: f64 = 300.0; // exports one app's grants may ask of one node per minute
const MAX_TRACKED_ACCOUNTS: usize = 4096; // accounts and apps whose bucket is kept at once
const RUN_EXPORT_READS: usize = 16; // file records one run export asks the leader for at once

const TOO_MANY_EXPORTS: &str = "TOO_MANY_EXPORTS";
const BAD_RECIPIENT: &str = "BAD_RECIPIENT";
const NO_SUCH_SEGMENT: &str = "NO_SUCH_SEGMENT";
const FILE_LOST: &str = "FILE_LOST";

/// A token bucket per account (`MAX_EXPORTS_PER_MINUTE`) and per app whose grants are used
/// (`app:<id>`, `MAX_GRANT_EXPORTS_PER_MINUTE`), each refilled evenly over a minute.
#[derive(Default)]
pub struct ExportLimits(Mutex<HashMap<String, (f64, Instant)>>);

impl ExportLimits {
    /// Takes a token from `key`'s bucket of `per_minute`; false when it is empty or the node
    /// tracks too many buckets.
    fn take(&self, key: &str, per_minute: f64) -> bool {
        let now = Instant::now();
        let mut buckets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let refill = |(tokens, at): &(f64, Instant)| {
            (tokens + now.duration_since(*at).as_secs_f64() * per_minute / 60.0).min(per_minute)
        };
        if buckets.len() >= MAX_TRACKED_ACCOUNTS && !buckets.contains_key(key) {
            buckets.retain(|_, b| refill(b) < per_minute);
            if buckets.len() >= MAX_TRACKED_ACCOUNTS {
                return false;
            }
        }
        let bucket = buckets.entry(key.to_owned()).or_insert((per_minute, now));
        let tokens = refill(bucket);
        if tokens < 1.0 {
            *bucket = (tokens, now);
            return false;
        }
        *bucket = (tokens - 1.0, now);
        true
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportBody {
    recipient: String,
}

/// `?grant=` on an export or a segment: an export grant one of the app's runs made for the caller.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportGrant {
    grant: Option<String>,
}

fn too_many_exports() -> ApiError {
    ApiError::new(
        429,
        TOO_MANY_EXPORTS,
        "too many exports; try again in a minute",
    )
}

/// The app whose file `raw` the caller may export with `grant`: one who reaches the app
/// (its access rule, as for a call), a person or an API key named by the grant, which still
/// holds, from a release that still grants exports. A grant that does not hold answers as a
/// missing file: it proves nothing.
async fn granted(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    raw: &[u8; 32],
    grant: &str,
) -> Result<AppRecord, ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    if app.executor != Executor::Component {
        return Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "only a component app holds files",
        ));
    }
    node.require_features(&[Feature::FileGrants]).await?;
    let p = gate(node, headers, &app, "__blob", false).await?;
    let holder = match &p.caller {
        Caller::Account { account } => format!("account:{account}"),
        Caller::ApiKey { key, .. } => format!("key:{key}"),
        Caller::Public | Caller::App { .. } | Caller::System | Caller::Visitor { .. } => {
            return Err(ApiError::unauthenticated("sign in to use an export grant"));
        }
    };
    let now = node.app_clock().now_ms();
    let holds = export_grant_holds(
        &node.export_grant_key(),
        &app.app_id,
        raw,
        &holder,
        grant,
        now,
    );
    if !holds || !node.grants_exports(&app.app_id, &app.bundle) {
        return Err(ApiError::not_found("no such file in this app"));
    }
    Ok(app)
}

/// The recipient key, 64 hex characters of an X25519 public key.
fn recipient_key(hex_key: &str) -> Result<[u8; 32], ApiError> {
    hex::decode(hex_key)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| ApiError::bad_request(BAD_RECIPIENT, "the recipient is 64 hex characters"))
}

/// The app's sealed file `id` as its leader holds it, else 404.
async fn sealed_file(
    node: &Node,
    app: &crate::types::AppRecord,
    raw: &[u8; 32],
) -> Result<(u64, crate::component::blobs::FileSeal), ApiError> {
    match node.file_record_strong(app, raw).await {
        // A run's log an earlier release kept may hold user data: it leaves the node no more.
        Some(Some((_, seal))) if seal.log || !seal.leaves() => {
            Err(ApiError::not_found("no such file in this app"))
        }
        Some(Some(record)) => Ok(record),
        Some(None) => Err(ApiError::not_found("no such file in this app")),
        None => Err(ApiError::unavailable("the app's leader did not answer")),
    }
}

/// Takes one export from `account`'s budget, else `429 TOO_MANY_EXPORTS`.
fn spend_export(node: &Node, account: &str) -> Result<(), ApiError> {
    if node.export_limits.take(account, MAX_EXPORTS_PER_MINUTE) {
        return Ok(());
    }
    Err(ApiError::new(
        429,
        TOO_MANY_EXPORTS,
        "too many exports; try again in a minute",
    ))
}

/// What an export answers for `app`'s sealed file `raw`, its data key wrapped to `recipient`.
async fn wrapped_file(
    node: &Node,
    app: &crate::types::AppRecord,
    raw: [u8; 32],
    recipient: &[u8; 32],
) -> Result<FileExport, ApiError> {
    let (size, seal) = sealed_file(node, app, &raw).await?;
    let opening = node
        .wrap_key_of(&app.app_id, &seal)
        .ok_or_else(|| ApiError::new(410, FILE_LOST, crate::component::blobs::LOST_IN_RESTORE))?;
    let data_key = unwrap_key(&opening, &app.app_id, &seal.wrapped_key.0)
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    let file_id = hex::encode(raw);
    let wrap = ExportWrap {
        app_id: &app.app_id,
        file_id: &file_id,
    };
    let (ephemeral, wrapped) = wrap_export(recipient, &wrap, &data_key).map_err(|e| {
        if e.downcast_ref::<LowOrder>().is_some() {
            ApiError::bad_request(BAD_RECIPIENT, "the recipient is not a usable X25519 key")
        } else {
            ApiError::internal(&e.to_string())
        }
    })?;
    Ok(FileExport {
        app: app.app_id.clone(),
        id: file_id,
        size,
        sha256: hex::encode(&seal.sha256.0),
        segments: seal.segments,
        ephemeral: hex::encode(ephemeral),
        wrapped: hex::encode(wrapped),
    })
}

/// Wrap the file's data key to `recipient`; answer what the client needs to fetch and open it.
pub async fn export(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
    Query(q): Query<ExportGrant>,
    Json(body): Json<ExportBody>,
) -> ApiResult<Json<FileExport>> {
    let raw = parse_blob_id(&id)?;
    let recipient = recipient_key(&body.recipient)?;
    let app = match q.grant.as_deref() {
        Some(grant) => {
            let app = granted(&node, &headers, &app_id, &raw, grant).await?;
            let bucket = format!("app:{}", app.app_id);
            if !node
                .export_limits
                .take(&bucket, MAX_GRANT_EXPORTS_PER_MINUTE)
            {
                return Err(too_many_exports());
            }
            app
        }
        None => {
            let (app, account, p) = files_gate_p(&node, &headers, &app_id, false).await?;
            reach_file(&node, &app, &p, &raw).await?;
            spend_export(&node, &account)?;
            app
        }
    };
    Ok(Json(wrapped_file(&node, &app, raw, &recipient).await?))
}

/// Every file an ended pipeline run's steps made, each as [`export`] answers it, all for one
/// export of the caller's budget.
pub async fn export_run(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
    Json(body): Json<ExportBody>,
) -> ApiResult<Json<PipelineRunExport>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = component_app(&node, &app_id).await?;
    // Reading a run takes `*`, so an API key scoped to files alone gets no run's outputs.
    let p = gate(&node, &headers, &app, "*", false).await?;
    let handles = |a: &&str| node.sys(|s| may_handle_files(s, &app, Some(a)));
    let Some(account) = p.caller.account().filter(handles).map(str::to_owned) else {
        return Err(ApiError::forbidden(
            "only those who handle the app's files export a run's outputs",
        ));
    };
    let recipient = recipient_key(&body.recipient)?;
    spend_export(&node, &account)?;
    let source = ended_run(&node, &app_id, &run, &p, false).await?;
    let ids: BTreeSet<String> = match &source.run.final_steps {
        // A run that holds its other files hands out only the finals it counted.
        Some(_) => source.run.final_files.keys().cloned().collect(),
        None => (source.run.steps.values())
            .flat_map(StepState::outputs)
            .map(|o| o.id.clone())
            .collect(),
    };
    let (node, app) = (&*node, &app);
    let ids: Vec<String> = ids.into_iter().collect();
    let results: Vec<_> = futures_util::stream::iter(ids.clone())
        .map(|id| async move { wrapped_file(node, app, parse_blob_id(&id)?, &recipient).await })
        .buffered(RUN_EXPORT_READS)
        .collect()
        .await;
    let (files, missing) = sort_exports(&ids, results)?;
    Ok(Json(PipelineRunExport { files, missing }))
}

/// The files of `results` (one per id of `ids`, in order), and the ids of those that are gone;
/// any other refusal fails the export.
fn sort_exports(
    ids: &[String],
    results: Vec<Result<FileExport, ApiError>>,
) -> Result<(Vec<FileExport>, Vec<String>), ApiError> {
    let (mut files, mut missing) = (Vec::new(), Vec::new());
    for (id, result) in ids.iter().zip(results) {
        match result {
            Ok(file) => files.push(file),
            Err(e) if e.status == 404 => missing.push(id.clone()),
            Err(e) => return Err(e),
        }
    }
    Ok((files, missing))
}

/// Segment `k` of a sealed file's ciphertext, raw: from this node's store, else a replica's.
pub async fn segment(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id, k)): Path<(String, String, String)>,
    Query(q): Query<ExportGrant>,
) -> Result<Response, ApiError> {
    let raw = parse_blob_id(&id)?;
    let app = match q.grant.as_deref() {
        Some(grant) => granted(&node, &headers, &app_id, &raw, grant).await?,
        None => {
            let (app, _account, p) = files_gate_p(&node, &headers, &app_id, false).await?;
            reach_segment(&node, &app, &p, &raw).await?;
            app
        }
    };
    let (_, seal) = sealed_file(&node, &app, &raw).await?;
    let hash = k
        .parse::<usize>()
        .ok()
        .and_then(|k| seal.segments.get(k))
        .ok_or_else(|| ApiError::new(404, NO_SUCH_SEGMENT, "the file has no such segment"))?;
    let bytes = node.segment_from(hash, &node.other_replicas(&app)).await?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

/// What `POST /apps/{app}/files/{id}/export` answers: the file's size, plaintext SHA-256 and
/// segments, and its data key wrapped to the recipient (`ephemeral`, `wrapped`).
#[derive(Debug, Serialize, Deserialize)]
pub struct FileExport {
    app: String,
    id: String,
    size: u64,
    sha256: String,
    segments: Vec<String>,
    ephemeral: String,
    wrapped: String,
}

/// What `POST /apps/{app}/pipeline-runs/{run}/export` answers: the files the run's final steps
/// made, and the ids of those the app no longer holds.
#[derive(Debug, Serialize, Deserialize)]
pub struct PipelineRunExport {
    files: Vec<FileExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    missing: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exported(id: &str) -> FileExport {
        FileExport {
            app: "app".into(),
            id: id.into(),
            size: 1,
            sha256: String::new(),
            segments: Vec::new(),
            ephemeral: String::new(),
            wrapped: String::new(),
        }
    }

    #[test]
    fn a_gone_file_is_listed_and_the_rest_are_exported() {
        let ids = ["a", "b", "c"].map(String::from);
        let results = vec![
            Ok(exported("a")),
            Err(ApiError::not_found("no such file in this app")),
            Ok(exported("c")),
        ];
        let (files, missing) = sort_exports(&ids, results).unwrap();
        assert_eq!(
            files.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
            ["a", "c"]
        );
        assert_eq!(missing, ["b"]);
    }

    #[test]
    fn any_other_error_fails_the_export() {
        let ids = ["a", "b"].map(String::from);
        let results = vec![Ok(exported("a")), Err(ApiError::unavailable("no leader"))];
        assert_eq!(sort_exports(&ids, results).unwrap_err().status, 503);
    }

    #[test]
    fn an_account_gets_its_exports_and_no_more_and_others_are_not_affected() {
        let limits = ExportLimits::default();
        let allowed = (0..100)
            .filter(|_| limits.take("a", MAX_EXPORTS_PER_MINUTE))
            .count();
        assert_eq!(allowed, MAX_EXPORTS_PER_MINUTE as usize);
        assert!(limits.take("b", MAX_EXPORTS_PER_MINUTE));
    }

    #[test]
    fn a_node_tracking_too_many_busy_accounts_refuses_a_new_one() {
        let limits = ExportLimits::default();
        for n in 0..MAX_TRACKED_ACCOUNTS {
            assert!(limits.take(&format!("account-{n}"), MAX_EXPORTS_PER_MINUTE));
        }
        assert!(!limits.take("one-more", MAX_EXPORTS_PER_MINUTE));
        assert!(limits.take("account-0", MAX_EXPORTS_PER_MINUTE));
    }
}
