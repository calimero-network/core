//! The gates the routes that bear files share: who may handle an app's files, how far a
//! pipeline key reaches, and when an app holds as many files as it may.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use std::collections::HashSet;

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
        .view(&crate::node::ViewRequest::new(
            app.app_id.clone(),
            crate::node::PIPELINE_VIEW.to_owned(),
            json!({ "pipelines": names, "fileIds": true }),
            p.caller.clone(),
        ))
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
        Some(_) | None => Ok(()),
    }
}
