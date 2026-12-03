//! The API's routes for blobs, files and resumable uploads.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use crate::system::cluster_version::Feature::MeteredBlobs;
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

/// A blob stored, and the index of the app's log entry that holds it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct BlobStored {
    #[serde(flatten)]
    blob: BlobView,
    index: u64,
}

/// A file stored, and the index of the app's log entry that holds it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct FileStored {
    #[serde(flatten)]
    file: FileView,
    index: u64,
}

/// `GET /apps/{app}/blobs`.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct BlobList {
    blobs: Vec<BlobView>,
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

/// Refuses `raw` when it is one of the component `app`'s files: only its code reads
/// those, so no route serves, replaces or deletes one.
async fn refuse_sealed_file(
    node: &Node,
    app: &crate::types::AppRecord,
    raw: &[u8; 32],
) -> Result<(), ApiError> {
    if app.executor != crate::types::Executor::Component {
        return Ok(());
    }
    match node.file_held_strong(app, raw).await {
        Some(false) => Ok(()),
        Some(true) => Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "a sealed file is read only by the app's code",
        )),
        None => Err(ApiError::unavailable("the app's leader did not answer")),
    }
}

/// The app's file `raw` as its leader holds it when `keep` accepts its record, else 404.
pub(super) async fn sealed_file(
    node: &Node,
    app: &crate::types::AppRecord,
    raw: &[u8; 32],
    keep: impl Fn(&crate::component::blobs::FileSeal) -> bool,
) -> Result<(u64, crate::component::blobs::FileSeal), ApiError> {
    match node.file_record_strong(app, raw).await {
        Some(Some((size, seal))) if keep(&seal) => Ok((size, seal)),
        Some(_) => Err(ApiError::not_found("no such file in this app")),
        None => Err(ApiError::unavailable("the app's leader did not answer")),
    }
}

#[derive(Deserialize)]
pub(super) struct BlobUploadQuery {
    /// Files have their own route; an old client's `?sealed=` is refused, not ignored.
    sealed: Option<bool>,
}

/// Upload a blob for an app: the body is its bytes. Anyone who may call the
/// app may add one; its runs then open it by id.
async fn blob_upload(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<BlobUploadQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<BlobStored>> {
    if q.sealed.is_some() {
        return Err(ApiError::bad_request(
            "USE_FILES_API",
            &format!("upload files to /apps/{app_id}/files"),
        ));
    }
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "__blob", true).await?;
    if p.caller.account().is_none() {
        return Err(ApiError::unauthenticated("sign in to upload"));
    }
    refuse_pipeline_key(&p)?;
    let size = body.len() as u64;
    if app.executor == crate::types::Executor::Component {
        refuse_full_app(&node, &app, size).await?;
    }
    // A component records the upload's content type.
    let mime = blob_mime(&headers)?;
    // The bytes of a file would claim its id.
    refuse_sealed_file(&node, &app, &sha256(&body)).await?;
    // Charged to the app's payer before any byte is stored, once every node keeps the charge
    // with the blob's record; below that version an upload is not charged.
    let metered = node.require_features(&[MeteredBlobs]).await.is_ok();
    if metered {
        node.count_file_bytes(&app_id, i64::try_from(size).unwrap_or(i64::MAX))
            .await?;
    }
    let pin = node
        .pin_on_leader(&app, vec![hex::encode(sha256(&body))])
        .await?;
    let stored = async {
        let id = node.store_blob(&body, Some(&app_id)).await?;
        let a = node
            .call(&CallRequest {
                // The gate's round covers the leader's checks (`Node::sys_fresh_from`).
                sys_index: p.sys_index,
                site: p.site(),
                ..CallRequest::host(
                    app_id.clone(),
                    "__blob",
                    json!({ "id": id, "size": size, "mime": mime, "metered": metered }),
                    p.caller,
                )
            })
            .await?;
        Ok::<_, ApiError>((id, a))
    }
    .await;
    node.unpin_on_leader(pin).await;
    // The record keeps the charge only when it took it: a refused upload, or bytes the app
    // already held charged, give it back.
    let kept = stored
        .as_ref()
        .is_ok_and(|(_, a)| a.result["metered"] == json!(true));
    if metered && !kept {
        node.refund_files(&app_id, size).await;
    }
    let (id, a) = stored?;
    let raw = parse_blob_id(&id)?;
    Ok(Json(BlobStored {
        blob: blob_json(&raw, size),
        index: a.index,
    }))
}

/// A component holds a bounded number of blobs and files (`MAX_COMPONENT_BLOBS`), and plain
/// blobs of at most `MAX_APP_BLOB_BYTES` in all, `size` more included.
pub(super) async fn refuse_full_app(
    node: &Node,
    app: &crate::types::AppRecord,
    size: u64,
) -> Result<(), ApiError> {
    use crate::component::blobs::{MAX_APP_BLOB_BYTES, MAX_COMPONENT_BLOBS};
    let stats = node.storage_stats(app).await?;
    if stats.blobs.len()
        + stats.files.len()
        + usize::try_from(stats.hidden_files).unwrap_or(usize::MAX)
        >= MAX_COMPONENT_BLOBS
    {
        return Err(ApiError::new(
            429,
            "QUOTA_EXCEEDED",
            "the app holds as many blobs as it may",
        ));
    }
    let held: u64 = stats.blobs.iter().map(|(_, size)| size).sum();
    if held.saturating_add(size) > MAX_APP_BLOB_BYTES {
        return Err(ApiError::new(
            429,
            "QUOTA_EXCEEDED",
            "the app holds as many blob bytes as it may",
        ));
    }
    Ok(())
}

/// A blob's content type as the uploader gave it (`Content-Type`, default
/// `application/octet-stream`): printable ASCII, at most `MAX_BLOB_MIME_BYTES`.
fn blob_mime(headers: &HeaderMap) -> Result<String, ApiError> {
    let Some(v) = headers.get(axum::http::header::CONTENT_TYPE) else {
        return Ok("application/octet-stream".to_owned());
    };
    let mime = v.to_str().unwrap_or_default();
    if mime.is_empty()
        || mime.len() > crate::component::blobs::MAX_BLOB_MIME_BYTES
        || !mime.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "unusable content type",
        ));
    }
    Ok(mime.to_owned())
}

/// `?grant=` on a download: a component's run handed it out.
#[derive(Deserialize)]
pub(super) struct BlobGrant {
    grant: Option<String>,
}

/// Download one of an app's blobs: as one who reaches the app, or, for a component, with a
/// grant one of its runs handed out (no session needed).
async fn blob_download(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
    Query(q): Query<BlobGrant>,
) -> Result<Response, ApiError> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let raw = parse_blob_id(&id)?;
    let component = app.executor == crate::types::Executor::Component;
    // A bad or expired grant answers as a missing blob: it proves nothing.
    let granted = match q.grant.as_deref() {
        Some(grant) => Some(
            component
                .then(|| {
                    crate::component::blobs::grant_epoch(
                        &node.blob_grant_key(),
                        &app.app_id,
                        &raw,
                        grant,
                        node.app_clock().now_ms(),
                    )
                })
                .flatten()
                .ok_or_else(|| ApiError::not_found("no such blob in this app"))?,
        ),
        None => {
            let p = gate(&node, &headers, &app, "__blob", false).await?;
            reach_file(&node, &app, &p, &raw).await?;
            None
        }
    };
    refuse_sealed_file(&node, &app, &raw).await?;
    // The app's leader decides: a replica that has not applied a delete or a revoke yet
    // still serves the blob and its old grants.
    let (published, epoch) = match node.blob_standing_strong(&app, &raw).await {
        Some(Some(standing)) => standing,
        Some(None) => return Err(ApiError::not_found("no such blob in this app")),
        None => return Err(ApiError::unavailable("the app's leader did not answer")),
    };
    // A published blob is served only through a grant made since its last revoke.
    if granted.is_some_and(|made| made != epoch) || (published && granted.is_none()) {
        return Err(ApiError::not_found("no such blob in this app"));
    }
    let hex_id = hex::encode(raw);
    let bytes = match node
        .engine
        .get_blob(&hex_id)
        .map_err(|e| ApiError::internal(&e.to_string()))?
    {
        Some(b) => b,
        None => node.fetch_blob(&hex_id).await?,
    };
    let mime = if component {
        node.blob_mime(&app, &raw)
            .unwrap_or_else(|| "application/octet-stream".to_owned())
    } else {
        "application/octet-stream".to_owned()
    };
    Ok(([(axum::http::header::CONTENT_TYPE, mime)], bytes).into_response())
}

/// The app's blobs.
async fn blob_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BlobList>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "__blob", false).await?;
    let held = key_files(&node, &app, &p).await?;
    let stats = node.storage_stats_strong(&app).await?;
    let blobs = (stats.blobs.iter())
        .filter(|(id, _)| held.as_ref().is_none_or(|h| h.contains(id)))
        .map(|(id, size)| blob_json(id, *size))
        .collect();
    Ok(Json(BlobList { blobs }))
}

/// One blob's size; 404 if the app has no such blob.
async fn blob_info(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
) -> ApiResult<Json<BlobView>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "__blob", false).await?;
    let raw = parse_blob_id(&id)?;
    reach_file(&node, &app, &p, &raw).await?;
    let stats = node.storage_stats_strong(&app).await?;
    if stats.files.iter().any(|(f, ..)| *f == raw) {
        return Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "a sealed file is read only by the app's code",
        ));
    }
    let size = stats
        .blobs
        .iter()
        .find(|(b, _)| *b == raw)
        .map(|(_, s)| *s)
        .ok_or_else(|| ApiError::not_found("no such blob in this app"))?;
    Ok(Json(blob_json(&raw, size)))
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

/// `403` for a pipeline key: it deletes and revokes nothing, and uploads no plain blob.
pub(super) fn refuse_pipeline_key(p: &Principal) -> Result<(), ApiError> {
    if p.pipeline_key() {
        return Err(ApiError::forbidden(
            "a pipeline key does not delete or revoke files",
        ));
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

/// Upload a file of up to one part (16 MiB): the body is its bytes, sealed under a key of its own.
async fn files_upload(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<FileStored>> {
    let (app, account) = files_gate(&node, &headers, &app_id, true).await?;
    refuse_full_app(&node, &app, 0).await?;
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
    refuse_full_app(&node, &app, 0).await?;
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

/// Delete one of the app's blobs: its owner's or an org admin's. The app
/// forgets it at once; the bytes leave every node unless another app marks
/// the same content.
async fn blob_delete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
) -> ApiResult<Json<Logged>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "__blob", true).await?;
    refuse_pipeline_key(&p)?;
    if !manages_app(&node, &app, p.caller.account()) {
        return Err(ApiError::forbidden(
            "only the app's owner or an org admin deletes its blobs",
        ));
    }
    let raw = parse_blob_id(&id)?;
    refuse_sealed_file(&node, &app, &raw).await?;
    if !node.blob_held(&app, &raw).await? {
        return Err(ApiError::not_found("no such blob in this app"));
    }
    let a = node
        .call(&CallRequest {
            // The gate's round covers the leader's checks (`Node::sys_fresh_from`).
            sys_index: p.sys_index,
            site: p.site(),
            ..CallRequest::host(
                app_id,
                "__blob_forget",
                json!({ "id": hex::encode(raw) }),
                p.caller,
            )
        })
        .await?;
    node.collect_blob(&raw).await;
    Ok(Json(Logged { index: a.index }))
}

/// Revoke the grants made so far for one of the app's published blobs: its owner's or an org
/// admin's. A grant made after this one holds.
async fn blob_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
) -> ApiResult<Json<Logged>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "__blob", true).await?;
    refuse_pipeline_key(&p)?;
    if !manages_app(&node, &app, p.caller.account()) {
        return Err(ApiError::forbidden(
            "only the app's owner or an org admin revokes grants",
        ));
    }
    let raw = parse_blob_id(&id)?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            site: p.site(),
            ..CallRequest::host(
                app_id,
                "__blob_revoke",
                json!({ "id": hex::encode(raw) }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::not_found("no such published blob in this app"));
    }
    Ok(Json(Logged { index: a.index }))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps/{app}/blobs", post(blob_upload).get(blob_list))
        .route(
            "/apps/{app}/blobs/{id}",
            get(blob_download).delete(blob_delete),
        )
        .route("/apps/{app}/blobs/{id}/info", get(blob_info))
        .route("/apps/{app}/blobs/{id}/revoke", post(blob_revoke))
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
