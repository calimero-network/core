//! The gates the routes that bear files share: who may handle an app's files, and when an app
//! holds as many files as it may.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;

/// A change logged on the app: the index of its entry.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Logged {
    pub(super) index: u64,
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

/// A component holds a bounded number of files (`MAX_COMPONENT_BLOBS`).
pub(super) async fn refuse_full_app(
    node: &Node,
    app: &crate::types::AppRecord,
) -> Result<(), ApiError> {
    let stats = node.storage_stats(app).await?;
    if stats.files.len() + usize::try_from(stats.hidden_files).unwrap_or(usize::MAX)
        >= crate::component::blobs::MAX_COMPONENT_BLOBS
    {
        return Err(ApiError::new(
            429,
            "QUOTA_EXCEEDED",
            "the app holds as many files as it may",
        ));
    }
    Ok(())
}
