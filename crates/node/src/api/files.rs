//! The API's routes for files and resumable uploads: an app's only bytes.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const REACH_TTL: Duration = Duration::from_secs(60); // a key's reach of a file, held across an export's segments
const MAX_REACHED: usize = 4096; // reaches held at once; the table starts over past it

/// The files a pipeline key reached lately, by app, key and file.
type Reached = HashMap<(String, String, [u8; 32]), Instant>;
static REACHED: Mutex<Option<Reached>> = Mutex::new(None);

fn blob_json(id: &[u8; 32], size: u64) -> BlobView {
    BlobView {
        blob_id: calimero_primitives::blobs::BlobId::from(*id).to_string(),
        id: hex::encode(id),
        size,
    }
}

/// A file as the routes show it: its size and SHA-256.
fn file_json(
    id: &[u8; 32],
    size: u64,
    sha256: &[u8; 32],
    types: &std::collections::BTreeMap<String, String>,
) -> FileView {
    FileView {
        blob: blob_json(id, size),
        sha256: hex::encode(sha256),
        content_type: types.get(&hex::encode(id)).cloned(),
    }
}

/// A blob of an app: its id (base58 `blobId` and hex `id`) and size.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BlobView {
    blob_id: String,
    id: String,
    size: u64,
}

/// A file of an app: its ids, size and SHA-256 (hex).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileView {
    #[serde(flatten)]
    blob: BlobView,
    sha256: String,
    /// The content type it was made or uploaded with; absent for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
}

/// A file stored, and the index of the app's log entry that holds it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct FileStored {
    #[serde(flatten)]
    file: FileView,
    index: u64,
}

/// `GET /apps/{app}/files`.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct FileList {
    files: Vec<FileView>,
}

/// A change logged on the app: the index of its entry.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Logged {
    pub(super) index: u64,
}

/// A component holds a bounded number of files (`MAX_COMPONENT_BLOBS`).
async fn refuse_full_app(node: &Node, app: &crate::types::AppRecord) -> Result<(), ApiError> {
    use crate::component::blobs::MAX_COMPONENT_BLOBS;
    let stats = node.storage_stats(app).await?;
    if stats.files.len() + usize::try_from(stats.hidden_files).unwrap_or(usize::MAX)
        >= MAX_COMPONENT_BLOBS
    {
        return Err(ApiError::new(
            429,
            "QUOTA_EXCEEDED",
            "the app holds as many files as it may",
        ));
    }
    Ok(())
}

/// The app and uploader name of a files route ([`Principal::uploader`]): a component app, and an
/// account that may handle its files (its owner or an organization member).
pub(super) async fn files_gate(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    write: bool,
) -> Result<(crate::types::AppRecord, String), ApiError> {
    let (app, uploader, _p) = files_gate_p(node, headers, app_id, write).await?;
    Ok((app, uploader))
}

/// [`files_gate`], and the caller too, for a route that reads files.
pub(super) async fn files_gate_p(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    write: bool,
) -> Result<(crate::types::AppRecord, String, Principal), ApiError> {
    let app_id = node.canonical_app_id(app_id);
    let app = node.app(&app_id).await?;
    let p = gate(node, headers, &app, "__blob", write).await?;
    let Some(account) = p.caller.account().map(str::to_owned) else {
        return Err(ApiError::unauthenticated("sign in to use files"));
    };
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "only a component app holds files",
        ));
    }
    if !node.sys(|s| may_handle_files(s, &app, Some(&account))) {
        return Err(ApiError::forbidden(
            "only the app's owner and its organization's members use its files",
        ));
    }
    let uploader = p.uploader().unwrap_or(account);
    Ok((app, uploader, p))
}

/// The files a pipeline key reaches: those its pipelines' runs took in or made, which holds a
/// file it uploaded once a run takes it in. `None`: the caller is not held to a pipeline's files.
pub(super) async fn key_files(
    node: &Node,
    app: &crate::types::AppRecord,
    p: &Principal,
) -> Result<Option<HashSet<[u8; 32]>>, ApiError> {
    let Some(names) = p.api_key.as_ref().and_then(|k| k.pipelines.clone()) else {
        return Ok(None);
    };
    #[cfg(feature = "testing")]
    crate::testing::count_key_scan();
    let answer = node
        .view(&crate::node::ViewRequest {
            app_id: app.app_id.clone(),
            method: crate::node::PIPELINE_VIEW.to_owned(),
            args: json!({ "pipelines": names, "fileIds": true }),
            caller: p.caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    // `pipelineKeyScope` is active, so every leader answers the ask; a missing list reaches none.
    let ids = answer.result["files"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    Ok(Some(
        ids.iter()
            .filter_map(|id| parse_blob_id(id.as_str()?).ok())
            .collect(),
    ))
}

/// `404` for a file a pipeline key does not reach.
pub(super) async fn reach_file(
    node: &Node,
    app: &crate::types::AppRecord,
    p: &Principal,
    raw: &[u8; 32],
) -> Result<(), ApiError> {
    match key_files(node, app, p).await? {
        Some(held) if !held.contains(raw) => Err(ApiError::not_found("no such file in this app")),
        Some(_) => {
            note_reach(app, p, raw);
            Ok(())
        }
        None => Ok(()),
    }
}

/// [`reach_file`] for a segment: a file the key reached within [`REACH_TTL`], by its export,
/// is not looked up again for each of its segments.
pub(super) async fn reach_segment(
    node: &Node,
    app: &crate::types::AppRecord,
    p: &Principal,
    raw: &[u8; 32],
) -> Result<(), ApiError> {
    if let Some(k) = p.api_key.as_ref().filter(|k| k.pipelines.is_some()) {
        let mut reached = REACHED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = reached
            .get_or_insert_default()
            .get(&(app.app_id.clone(), k.key_id.clone(), *raw));
        if at.is_some_and(|at| at.elapsed() < REACH_TTL) {
            return Ok(());
        }
    }
    reach_file(node, app, p, raw).await
}

/// Records that the pipeline key of `p` reached file `raw` of `app` just now.
fn note_reach(app: &crate::types::AppRecord, p: &Principal, raw: &[u8; 32]) {
    let Some(k) = p.api_key.as_ref().filter(|k| k.pipelines.is_some()) else {
        return;
    };
    let mut reached = REACHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let table = reached.get_or_insert_default();
    if table.len() >= MAX_REACHED {
        table.clear();
    }
    let _prev = table.insert((app.app_id.clone(), k.key_id.clone(), *raw), Instant::now());
}

/// `403` for a pipeline key, on a route it may not take.
pub(super) fn refuse_pipeline_key(p: &Principal) -> Result<(), ApiError> {
    if p.pipeline_key() {
        return Err(ApiError::forbidden("a pipeline key may not do this"));
    }
    Ok(())
}

/// A file a node committed, as the routes answer it.
fn uploaded_json(up: &crate::node::Uploaded) -> Result<FileStored, ApiError> {
    let sha256 = <[u8; 32]>::try_from(up.mark.sha256.0.as_slice())
        .map_err(|_| ApiError::internal("bad file mark"))?;
    Ok(FileStored {
        file: FileView {
            content_type: up.mark.content_type.clone(),
            ..file_json(
                &parse_blob_id(&up.mark.id)?,
                up.mark.size,
                &sha256,
                &std::collections::BTreeMap::new(),
            )
        },
        index: up.index,
    })
}

/// Upload a file of up to one part (16 MiB): the body is its bytes.
async fn files_upload(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<FileStored>> {
    let (app, account) = files_gate(&node, &headers, &app_id, true).await?;
    refuse_full_app(&node, &app).await?;
    let named = (headers.get(axum::http::header::CONTENT_TYPE))
        .map(|v| v.to_str().map_err(|_| bad_content_type()))
        .transpose()?;
    // Every client sends a single upload as `application/octet-stream`: that names no type.
    let content_type =
        content_type_of(named.filter(|t| !t.eq_ignore_ascii_case("application/octet-stream")))?;
    let up = node.upload_file(&app, body, &account, content_type).await?;
    Ok(Json(uploaded_json(&up)?))
}

/// A file's content type as a request names it: none for none, else 1 to
/// [`calimero_app_host::MAX_CONTENT_TYPE_BYTES`] bytes of printable ASCII (`400 BAD_CONTENT_TYPE`).
fn content_type_of(named: Option<&str>) -> Result<Option<String>, ApiError> {
    match named {
        None => Ok(None),
        Some(t) if calimero_app_host::is_content_type(t) => Ok(Some(t.to_owned())),
        Some(_) => Err(bad_content_type()),
    }
}

fn bad_content_type() -> ApiError {
    ApiError::bad_request(
        "BAD_CONTENT_TYPE",
        "a content type is 1 to 127 bytes of printable ASCII",
    )
}

/// The app's files: size and plaintext SHA-256, never a key.
async fn files_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<FileList>> {
    let (app, _account, p) = files_gate_p(&node, &headers, &app_id, false).await?;
    let held = key_files(&node, &app, &p).await?;
    let stats = node.storage_stats_strong(&app).await?;
    let files = (stats.files.iter())
        .filter(|(id, ..)| held.as_ref().is_none_or(|h| h.contains(id)))
        .map(|(id, size, h)| file_json(id, *size, h, &stats.content_types))
        .collect();
    Ok(Json(FileList { files }))
}

/// One file's size and plaintext SHA-256; 404 if the app has no such file.
async fn file_info(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
) -> ApiResult<Json<FileView>> {
    let (app, _account, p) = files_gate_p(&node, &headers, &app_id, false).await?;
    let raw = parse_blob_id(&id)?;
    reach_file(&node, &app, &p, &raw).await?;
    let stats = node.storage_stats_strong(&app).await?;
    let (_, size, sha256) = (stats.files.iter().find(|(f, ..)| *f == raw))
        .ok_or_else(|| ApiError::not_found("no such file in this app"))?;
    Ok(Json(file_json(&raw, *size, sha256, &stats.content_types)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct BeginUpload {
    size: u64,
    /// The file's content type (printable ASCII, at most 127 bytes); none for none.
    #[serde(default)]
    content_type: Option<String>,
}

/// Begin an upload session for a file of `size` bytes.
async fn upload_begin(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<BeginUpload>,
) -> ApiResult {
    let (app, account) = files_gate(&node, &headers, &app_id, true).await?;
    refuse_full_app(&node, &app).await?;
    let content_type = content_type_of(body.content_type.as_deref())?;
    let op = crate::node::UploadOp::Begin {
        size: body.size,
        content_type,
    };
    Ok(Json(node.upload_op(&app, &account, op).await?))
}

/// Where an upload session is: the next part it takes.
async fn upload_status(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, upload)): Path<(String, String)>,
) -> ApiResult {
    let (app, account) = files_gate(&node, &headers, &app_id, false).await?;
    let op = crate::node::UploadOp::Status { upload };
    Ok(Json(node.upload_op(&app, &account, op).await?))
}

/// Part `k` of an upload session: the raw bytes, exactly `partBytes` but for the last part.
async fn upload_part(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, upload, k)): Path<(String, String, String)>,
    body: axum::body::Bytes,
) -> ApiResult {
    let (app, account) = files_gate(&node, &headers, &app_id, true).await?;
    let k = k
        .parse()
        .map_err(|_| ApiError::bad_request("BAD_REQUEST", "a part number is a whole number"))?;
    let op = crate::node::UploadOp::Part {
        upload,
        k,
        bytes: body,
    };
    Ok(Json(node.upload_op(&app, &account, op).await?))
}

/// Charge the file and commit it: every part must be in.
async fn upload_complete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, upload)): Path<(String, String)>,
) -> ApiResult<Json<FileStored>> {
    let (app, account) = files_gate(&node, &headers, &app_id, true).await?;
    let op = crate::node::UploadOp::Complete { upload };
    let up = node.upload_op(&app, &account, op).await?;
    let up = serde_json::from_value(up).map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(uploaded_json(&up)?))
}

/// End an upload session and drop its bytes.
async fn upload_abort(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, upload)): Path<(String, String)>,
) -> ApiResult {
    let (app, account) = files_gate(&node, &headers, &app_id, true).await?;
    let op = crate::node::UploadOp::Abort { upload };
    Ok(Json(node.upload_op(&app, &account, op).await?))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps/{app}/files", post(files_upload).get(files_list))
        .route("/apps/{app}/files/uploads", post(upload_begin))
        .route(
            "/apps/{app}/files/uploads/{upload}",
            get(upload_status).delete(upload_abort),
        )
        .route(
            "/apps/{app}/files/uploads/{upload}/parts/{k}",
            put(upload_part),
        )
        .route(
            "/apps/{app}/files/uploads/{upload}/complete",
            post(upload_complete),
        )
        .route("/apps/{app}/files/public", get(public_files::list))
        .route("/apps/{app}/files/grants", post(file_grants::set))
        .route("/apps/{app}/files/exports", get(file_grants::exports))
        .route("/apps/{app}/files/{id}", get(file_info))
        .route(
            "/apps/{app}/files/{id}/public",
            get(public_files::read)
                .post(public_files::approve)
                .delete(public_files::make_private),
        )
        .route("/apps/{app}/files/{id}/export", post(exports::export))
        .route("/apps/{app}/files/{id}/segments/{k}", get(exports::segment))
        .route(
            "/apps/{app}/pipeline-runs/{run}/export",
            post(exports::export_run),
        )
}
