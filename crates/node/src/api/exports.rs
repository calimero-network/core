//! `POST /apps/{app}/files/{id}/export` and `GET /apps/{app}/files/{id}/segments/{k}`: taking a
//! file out of the node over the sealed channel, its record first (size, SHA-256 and segment
//! list), then each segment, which the client checks against the record.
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
use calimero_sealed::file::SEGMENT_BYTES;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use super::app_export::exportable;
use super::files::{files_gate_p, reach_file, reach_segment, sealed_file};
use super::pipeline_receipt::ended_run;
use super::pipelines::component_app;
use super::{gate, may_handle_files, parse_blob_id, ApiResult, Principal};
use crate::component::StepState;
use crate::error::ApiError;
use crate::files::export_grant_holds;
use crate::node::Node;
use crate::system::cluster_version::Feature;
use crate::types::{AppRecord, Caller};

const MAX_EXPORTS_PER_MINUTE: f64 = 30.0; // exports one account may ask of one node per minute
const MAX_GRANT_EXPORTS_PER_MINUTE: f64 = 300.0; // exports one app's grants may ask of one node per minute
const MAX_TRACKED_ACCOUNTS: usize = 4096; // accounts and apps whose bucket is kept at once
const RUN_EXPORT_READS: usize = 16; // file records one run export asks the leader for at once

const TOO_MANY_EXPORTS: &str = "TOO_MANY_EXPORTS";
const NO_SUCH_SEGMENT: &str = "NO_SUCH_SEGMENT";

/// A token bucket per account, per app whose grants are used (`app:<id>`) and per public read
/// scope (`public:<id>`, `public:*`), each refilled evenly over a minute.
#[derive(Default)]
pub struct ExportLimits(Mutex<HashMap<String, (f64, Instant, f64)>>);

impl ExportLimits {
    /// Takes a token from `key`'s bucket of `per_minute`; false when it is empty or the node
    /// tracks too many buckets.
    pub(super) fn take(&self, key: &str, per_minute: f64) -> bool {
        self.take_many(key, per_minute, 1.0)
    }

    /// Takes `cost` tokens, at most `per_minute`, from `key`'s bucket, or none.
    pub(super) fn take_many(&self, key: &str, per_minute: f64, cost: f64) -> bool {
        let now = Instant::now();
        let mut buckets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let refill = |(tokens, at, rate): &(f64, Instant, f64)| {
            (tokens + now.duration_since(*at).as_secs_f64() * rate / 60.0).min(*rate)
        };
        if buckets.len() >= MAX_TRACKED_ACCOUNTS && !buckets.contains_key(key) {
            buckets.retain(|_, b| refill(b) < b.2);
            if buckets.len() >= MAX_TRACKED_ACCOUNTS {
                return false;
            }
        }
        let bucket = buckets
            .entry(key.to_owned())
            .or_insert((per_minute, now, per_minute));
        let tokens = refill(bucket);
        if tokens < cost {
            bucket.0 = tokens;
            bucket.1 = now;
            return false;
        }
        bucket.0 = tokens - cost;
        bucket.1 = now;
        true
    }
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
/// holds, from a release that still grants exports, and the caller too, of a file that is not
/// received bytes. A grant that does not hold answers as a missing file: it proves nothing.
async fn granted(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    raw: &[u8; 32],
    grant: &str,
) -> Result<(AppRecord, Principal), ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    app.require_files_app()?;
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
    match node.file_record_strong(&app, raw).await {
        Some(Some((_, seal))) if !seal.sources.is_empty() => {
            Err(ApiError::not_found("no such file in this app"))
        }
        Some(_) => Ok((app, p)),
        None => Err(ApiError::unavailable("the app's leader did not answer")),
    }
}

/// The app's file `id` as its leader holds it, else 404. A run's log, a file a pipeline run holds
/// and a run-scoped file leave the node no more.
async fn exported_file(
    node: &Node,
    app: &crate::types::AppRecord,
    raw: &[u8; 32],
) -> Result<(u64, crate::component::blobs::FileSeal), ApiError> {
    sealed_file(node, app, raw, exportable).await
}

/// Lets a session on the app's own page take `bytes` of the files `refs` (hex) as a stream does:
/// the release declares `bytes.egress`, the owner's switch is on, as is every app the bytes came
/// from, and the release is logged first, else a missing file. Any other caller passes.
async fn release(
    node: &Node,
    app: &AppRecord,
    p: &Principal,
    refs: Vec<String>,
    bytes: u64,
) -> Result<(), ApiError> {
    if p.bound_app().is_none() {
        return Ok(());
    }
    let sources = node.sources_of(app, &refs).await?;
    node.egress_stream(app, &p.caller, (refs, &sources), bytes)
        .await
}

/// Takes one export from `account`'s budget, else `429 TOO_MANY_EXPORTS`.
pub(super) fn spend_export(node: &Node, account: &str) -> Result<(), ApiError> {
    if node
        .api_limits
        .exports()
        .take(account, MAX_EXPORTS_PER_MINUTE)
    {
        return Ok(());
    }
    Err(too_many_exports())
}

/// What an export answers for `app`'s file `raw`: its record, which the client fetches and
/// checks the segments against.
async fn file_export(
    node: &Node,
    app: &crate::types::AppRecord,
    raw: [u8; 32],
) -> Result<FileExport, ApiError> {
    let (size, seal) = exported_file(node, app, &raw).await?;
    Ok(FileExport {
        app: app.app_id.clone(),
        id: hex::encode(raw),
        size,
        sha256: hex::encode(&seal.sha256.0),
        segments: seal.segments,
    })
}

/// The file's record: what the client needs to fetch its segments and check them.
pub async fn export(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
    Query(q): Query<ExportGrant>,
) -> ApiResult<Json<FileExport>> {
    let raw = parse_blob_id(&id)?;
    let (app, p) = match q.grant.as_deref() {
        Some(grant) => {
            let (app, p) = granted(&node, &headers, &app_id, &raw, grant).await?;
            let bucket = format!("app:{}", app.app_id);
            if !node
                .api_limits
                .exports()
                .take(&bucket, MAX_GRANT_EXPORTS_PER_MINUTE)
            {
                return Err(too_many_exports());
            }
            (app, p)
        }
        None => {
            let (app, account, p) = files_gate_p(&node, &headers, &app_id, false).await?;
            reach_file(&node, &app, &p, &raw).await?;
            spend_export(&node, &account)?;
            (app, p)
        }
    };
    let file = file_export(&node, &app, raw).await?;
    release(&node, &app, &p, vec![file.id.clone()], file.size).await?;
    Ok(Json(file))
}

/// Every file an ended pipeline run's steps made, each as [`export`] answers it, all for one
/// export of the caller's budget.
pub async fn export_run(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
) -> ApiResult<Json<PipelineRunExport>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = component_app(&node, &app_id).await?;
    // Reading a run takes `*`, so an API key scoped to files alone gets no run's outputs.
    let p = gate(&node, &headers, &app, "*", false).await?;
    let handles = |a: &&str| may_handle_files(&node, &app, Some(a));
    let Some(account) = p.caller.account().filter(handles).map(str::to_owned) else {
        return Err(ApiError::forbidden(
            "only those who handle the app's files export a run's outputs",
        ));
    };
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
        .map(|id| async move { file_export(node, app, parse_blob_id(&id)?).await })
        .buffered(RUN_EXPORT_READS)
        .collect()
        .await;
    let (files, missing) = sort_exports(&ids, results)?;
    if !files.is_empty() {
        let refs = files.iter().map(|f| f.id.clone()).collect();
        release(node, app, &p, refs, files.iter().map(|f| f.size).sum()).await?;
    }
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

/// Segment `k` of a file, raw: from this node's store, else a replica's.
pub async fn segment(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id, k)): Path<(String, String, String)>,
    Query(q): Query<ExportGrant>,
) -> Result<Response, ApiError> {
    let raw = parse_blob_id(&id)?;
    let (app, p) = match q.grant.as_deref() {
        Some(grant) => granted(&node, &headers, &app_id, &raw, grant).await?,
        None => {
            let (app, _account, p) = files_gate_p(&node, &headers, &app_id, false).await?;
            reach_segment(&node, &app, &p, &raw).await?;
            (app, p)
        }
    };
    let (size, seal) = exported_file(&node, &app, &raw).await?;
    let no_segment = || ApiError::new(404, NO_SUCH_SEGMENT, "the file has no such segment");
    let k = k.parse::<usize>().map_err(|_| no_segment())?;
    let hash = seal.segments.get(k).ok_or_else(no_segment)?;
    let len = size
        .saturating_sub((k * SEGMENT_BYTES) as u64)
        .min(SEGMENT_BYTES as u64);
    release(&node, &app, &p, vec![hex::encode(raw)], len).await?;
    let bytes = node.segment_from(hash, &node.other_replicas(&app)).await?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

/// What `POST /apps/{app}/files/{id}/export` answers: the file's size, SHA-256 and segments.
#[derive(Debug, Serialize, Deserialize)]
pub struct FileExport {
    app: String,
    id: String,
    size: u64,
    sha256: String,
    segments: Vec<String>,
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

    #[test]
    fn a_full_table_judges_each_bucket_by_its_own_rate() {
        let limits = ExportLimits::default();
        for n in 0..MAX_TRACKED_ACCOUNTS {
            assert!(limits.take(&format!("app:{n}"), MAX_GRANT_EXPORTS_PER_MINUTE));
        }
        assert!(!limits.take("account", MAX_EXPORTS_PER_MINUTE));
    }
}
