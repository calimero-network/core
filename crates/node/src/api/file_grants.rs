//! The owner's switch of an app's file grants, and the export log
//! ([Turning grants off](https://calimero-network.github.io/core/protocol/blobs/#turning-grants-off),
//! [The export log](https://calimero-network.github.io/core/protocol/blobs/#the-export-log)).
//!
//! - `POST /apps/{app}/files/grants`: the instance's owner or an admin of its organization
//!   turns the app's file grants off (`{ off: true }`) or on again, with a passkey either way.
//!   While off, no export grant a run made is honoured and no approved public file is served;
//!   the members' own exports go on.
//! - `GET /apps/{app}/files/exports`: they read the switch and the app's export log: every
//!   export with a grant, and the public reads each node served, counted per file and logged
//!   once a minute ([`PublicReads`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::files::Logged;
use super::public_files::manager;
use super::{consent, ApiResult};
use crate::app::Status;
use crate::component::blobs::{ExportRow, GrantsSwitch};
use crate::error::ApiError;
use crate::node::{CallRequest, Node};
use crate::system::cluster_version::Feature;
use crate::types::Caller;

/// How often a node logs the public reads it counted.
pub const PUBLIC_READS_FLUSH: Duration = Duration::from_secs(60);
/// Files whose public reads one node counts between two flushes; a read of another file past
/// it is served and not counted.
pub const MAX_COUNTED_FILES: usize = 4_096;

/// What `POST /apps/{app}/files/grants` takes.
#[derive(Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema), schema(as = FileGrantsBody))]
#[serde(deny_unknown_fields)]
pub struct GrantsBody {
    /// `true` to turn the app's file grants off, `false` to turn them on again.
    off: bool,
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    confirm: Option<super::ConfirmBody>,
}

/// What `GET /apps/{app}/files/exports` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct FileExports {
    /// The switch as last set; none while it never was (grants on).
    grants: Option<GrantsSwitch>,
    /// The export log, oldest first.
    exports: Vec<ExportRow>,
}

/// Turn the app's file grants off or on again: its owner or an admin, with a passkey over
/// `{ off }`.
pub(super) async fn set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<GrantsBody>,
) -> ApiResult<Json<Logged>> {
    let (p, app) = manager(&node, &headers, &app_id).await?;
    node.require_features(&[Feature::FileExportControl]).await?;
    let account = p.account()?;
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        "__file_grants",
        &json!({ "off": body.off }),
        body.confirm,
    )
    .await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__file_grants",
                json!({ "off": body.off, "by": format!("account:{account}") }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::unavailable("the switch could not be logged"));
    }
    Ok(Json(Logged { index: a.index }))
}

/// The switch and the export log, for the app's owner and admins.
pub(super) async fn exports(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<FileExports>> {
    let (_p, app) = manager(&node, &headers, &app_id).await?;
    node.require_features(&[Feature::FileExportControl]).await?;
    let (grants, exports) = node.file_exports_strong(&app).await?;
    Ok(Json(FileExports { grants, exports }))
}

/// The public reads a node served since its last flush, per app and file: how many, and when
/// the first was (the node's app clock). Logged once a [`PUBLIC_READS_FLUSH`] as one export
/// log row per file, so a busy public file costs one entry a minute per node, not one a read.
/// A node that stops before its flush loses at most that minute's counts.
#[derive(Default)]
pub struct PublicReads(Mutex<Counted>);

/// Public reads by app and file: how many, and when the first was.
type Counted = HashMap<(String, [u8; 32]), (u64, u64)>;

impl PublicReads {
    /// Counts one read of `app`'s file `id` at `now_ms`; false when the node already counts
    /// [`MAX_COUNTED_FILES`] other files.
    pub(super) fn count(&self, app: &str, id: [u8; 32], now_ms: u64) -> bool {
        let mut reads = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (app.to_owned(), id);
        if reads.len() >= MAX_COUNTED_FILES && !reads.contains_key(&key) {
            return false;
        }
        let entry = reads.entry(key).or_insert((0, now_ms));
        entry.0 += 1;
        true
    }

    fn take(&self) -> Counted {
        std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Puts back counts a flush could not log, merged with those counted meanwhile.
    fn restore(&self, app: String, id: [u8; 32], (count, first_ms): (u64, u64)) {
        let mut reads = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = reads.entry((app, id)).or_insert((0, first_ms));
        entry.0 += count;
        entry.1 = entry.1.min(first_ms);
    }
}

impl Node {
    /// Logs the public reads this node counted, one export log row per file; a row the app's
    /// leader did not take is kept for the next flush. Nothing is logged below
    /// [`Feature::FileExportControl`].
    pub async fn flush_public_reads(&self) {
        let counted = self.public_reads.take();
        if !self.sys(|s| s.cluster_brings(Feature::FileExportControl)) {
            return;
        }
        for ((app, id), (count, first_ms)) in counted {
            let logged = self
                .call(&CallRequest::host(
                    app.clone(),
                    "__file_exported",
                    json!({
                        "id": hex::encode(id), "by": "public", "count": count, "firstMs": first_ms
                    }),
                    Caller::System,
                ))
                .await;
            match logged {
                Ok(a) if a.status == Status::Ok => {}
                // The app is gone: its counts with it.
                Err(e) if e.status == 404 => {}
                _ => self.public_reads.restore(app, id, (count, first_ms)),
            }
        }
    }

    /// The app's file grants switch and its export log, as its leader holds them.
    pub(crate) async fn file_exports_strong(
        &self,
        app: &crate::types::AppRecord,
    ) -> Result<(Option<GrantsSwitch>, Vec<ExportRow>), ApiError> {
        type Answer = (Option<GrantsSwitch>, Vec<ExportRow>);
        if let Some(g) = self.hosted(&app.app_id) {
            if let Ok(answer) = g.read_strong(|m, _| m.file_exports()).await {
                return Ok(answer);
            }
        }
        let body = json!({ "app": app.app_id, "strong": true, "exports": true });
        for id in &app.replicas {
            let Some(addr) = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone())) else {
                continue;
            };
            let Ok(v) = self.peer_forward(&addr, "internal/storage", &body).await else {
                continue;
            };
            let parsed = serde_json::from_value::<Option<GrantsSwitch>>(v["grants"].clone())
                .and_then(|g| Ok((g, serde_json::from_value(v["exports"].clone())?)));
            if let Ok(answer) = parsed {
                return Ok::<Answer, ApiError>(answer);
            }
        }
        Err(ApiError::unavailable("no replica answered"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_reads_count_per_file_up_to_a_bound_and_merge_back() {
        let reads = PublicReads::default();
        assert!(reads.count("a", [1; 32], 10));
        assert!(reads.count("a", [1; 32], 20));
        assert!(reads.count("b", [1; 32], 30));
        let taken = reads.take();
        assert_eq!(taken[&("a".to_owned(), [1; 32])], (2, 10));
        assert_eq!(taken[&("b".to_owned(), [1; 32])], (1, 30));
        assert!(reads.count("a", [1; 32], 40));
        reads.restore("a".to_owned(), [1; 32], (2, 10));
        assert_eq!(reads.take()[&("a".to_owned(), [1; 32])], (3, 10));
        for n in 0..MAX_COUNTED_FILES {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&(n as u64).to_be_bytes());
            assert!(reads.count("a", id, 0));
        }
        assert!(!reads.count("a", [9; 32], 0), "a file past the bound");
        assert!(reads.count("a", [0; 32], 0), "a counted file still counts");
    }
}
