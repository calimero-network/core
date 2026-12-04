//! The owner's switch of an app's bytes egress, and its log
//! ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)).
//!
//! - `POST /apps/{app}/egress/bytes`: the instance's owner or an admin of its organization
//!   turns it on (`{ on: true }`) or off, with a passkey either way. A new install starts off.
//! - `GET /apps/{app}/egress/bytes`: they read the switch and whether the release declares it.
//! - `GET /apps/{app}/egress/bytes/log`: they read the log of every stream to a caller outside
//!   the owner and the organization's members.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinHandle;

use super::files::Logged;
use super::{consent, holder, manages_app, may_handle_files, ApiResult};
use crate::app::Status;
use crate::component::blobs::{
    EgressRow, EgressState, EgressSwitch, EgressTotals, MAX_EGRESS_ROW_REFS,
};
use crate::component::{parse_hex32, Egressed};
use crate::error::ApiError;
use crate::node::{require_caught_up, CallRequest, Node, Opened};
use crate::types::{AppRecord, Caller};

const NOT_DECLARED: &str = "BYTES_EGRESS_NOT_DECLARED";
pub(crate) const EGRESS_UNCONFIRMED: &str = "EGRESS_UNCONFIRMED"; // a view whose switch could not be confirmed
const EGRESS_RECHECK: Duration = Duration::from_millis(250); // how often a non-member's stream asks if egress is still on
const EGRESS_GRACE: Duration = Duration::from_secs(5); // how long a stream goes on without a confirmation

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route(
            "/apps/{app}/egress/bytes",
            get(bytes_egress_read).post(bytes_egress_set),
        )
        .route("/apps/{app}/egress/bytes/log", get(bytes_egress_log))
}

/// What `POST /apps/{app}/egress/bytes` takes.
#[derive(Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema), schema(as = BytesEgressBody))]
#[serde(deny_unknown_fields)]
pub struct EgressBody {
    /// `true` to turn the app's bytes egress on, `false` to turn it off.
    on: bool,
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    confirm: Option<super::ConfirmBody>,
}

/// What `GET /apps/{app}/egress/bytes` answers.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BytesEgress {
    /// Whether the app's release declares `bytes.egress`.
    declared: bool,
    /// The switch as last set; none while it never was (off).
    switch: Option<EgressSwitch>,
}

/// What `GET /apps/{app}/egress/bytes/log` and `GET /apps/{app}/export/log` answer.
#[derive(Debug, Serialize, Deserialize)]
pub struct BytesEgressLog {
    /// The newest rows, oldest first.
    pub(super) rows: Vec<EgressRow>,
    /// Streams and bytes ever logged, which trimming the rows does not lower.
    pub(super) totals: EgressTotals,
}

/// The caller and the app, when the caller is the app's owner or manages its organization's
/// apps; anyone else is refused as for an app they cannot see. `what` finishes "only the app's
/// owner or an admin of its organization ...".
pub(super) async fn manager(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    what: &str,
) -> Result<(super::Principal, AppRecord), ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    crate::types::require_files_app(&app)?;
    let p = holder(node, headers).await?;
    require_caught_up(node.org_fresh(&app.org).await)?;
    p.within(node, &app)?;
    if !manages_app(node, &app, p.caller.account()) {
        let refused = ApiError::forbidden(&format!(
            "only the app's owner or an admin of its organization {what}"
        ));
        return Err(super::apps::hidden_from(
            node,
            &app,
            p.caller.account(),
            refused,
        ));
    }
    Ok((p, app))
}

/// Turn the app's bytes egress on or off: its owner or an admin, with a passkey over `{ on }`.
pub(super) async fn bytes_egress_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<EgressBody>,
) -> ApiResult<Json<Logged>> {
    let (p, app) = manager(&node, &headers, &app_id, "sets its bytes egress").await?;
    if body.on && !node.declares_bytes_egress(&app.app_id, &app.bundle) {
        return Err(ApiError::new(
            409,
            NOT_DECLARED,
            "the app's release does not declare bytes.egress",
        ));
    }
    let account = p.account()?;
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        "__bytes_egress",
        &json!({ "on": body.on }),
        body.confirm,
    )
    .await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__bytes_egress",
                json!({ "on": body.on, "by": format!("account:{account}"), "epoch": app.egress_epoch }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::unavailable("the switch could not be logged"));
    }
    Ok(Json(Logged { index: a.index }))
}

/// The switch and whether the release declares egress, for the app's owner and admins.
pub(super) async fn bytes_egress_read(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BytesEgress>> {
    let (_p, app) = manager(&node, &headers, &app_id, "reads its bytes egress").await?;
    let state = node.bytes_egress_strong(&app, false).await?;
    Ok(Json(BytesEgress {
        declared: node.declares_bytes_egress(&app.app_id, &app.bundle),
        switch: state.switch.map(|s| EgressSwitch {
            on: s.on && s.epoch == app.egress_epoch,
            ..s
        }),
    }))
}

/// The egress log, for the app's owner and admins.
pub(super) async fn bytes_egress_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BytesEgressLog>> {
    let (_p, app) = manager(&node, &headers, &app_id, "reads its bytes egress log").await?;
    let EgressState { rows, totals, .. } = node.bytes_egress_strong(&app, true).await?;
    Ok(Json(BytesEgressLog { rows, totals }))
}

/// A non-member's stream asking, off its send loop, whether egress is still on for its app and
/// for the apps its bytes came from: a definite off cuts it at once, a check that cannot be
/// answered only once none was for [`EGRESS_GRACE`].
pub(crate) struct EgressWatch {
    app: AppRecord,
    sources: Vec<String>,
    confirmed: Instant,
    asked: Instant,
    check: Option<JoinHandle<Result<bool, ApiError>>>,
}

impl EgressWatch {
    pub(crate) fn new(app: AppRecord, sources: Vec<String>) -> Self {
        Self {
            app,
            sources,
            confirmed: Instant::now(),
            asked: Instant::now(),
            check: None,
        }
    }

    /// Whether the stream may send on, else why it is cut.
    pub(crate) async fn keep(&mut self, node: &Arc<Node>) -> Result<(), &'static str> {
        if self.check.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Some(check) = self.check.take() {
                match check.await {
                    Ok(Ok(false)) => return Err("bytes egress was turned off"),
                    Ok(Ok(true)) => self.confirmed = Instant::now(),
                    Ok(Err(_)) | Err(_) => {}
                }
            }
        }
        if self.check.is_none() && self.asked.elapsed() >= EGRESS_RECHECK {
            self.asked = Instant::now();
            let (node, app) = (Arc::clone(node), self.app.clone());
            let sources = self.sources.clone();
            self.check = Some(tokio::spawn(async move {
                Ok(node.egress_open_now(&app).await? && node.sources_open(&sources).await?)
            }));
        }
        if self.confirmed.elapsed() >= tuned!(node, EGRESS_GRACE, EGRESS_GRACE) {
            return Err("bytes egress could not be confirmed");
        }
        Ok(())
    }
}

/// How a row names `caller`.
pub(crate) fn named(caller: &Caller) -> String {
    match caller {
        Caller::Account { account } => format!("account:{account}"),
        Caller::ApiKey { key, .. } => format!("key:{key}"),
        Caller::Visitor { key, .. } => format!("visitor:{key}"),
        Caller::Public => "public".to_owned(),
        Caller::App { .. } | Caller::System => "app".to_owned(),
    }
}

/// What the `__exported` entry carries: the refs its row keeps and how many there were, so an
/// export of any number of files fits one entry.
fn exported_args(mut refs: Vec<String>, account: &str, bytes: u64) -> serde_json::Value {
    let ref_count = refs.len();
    refs.truncate(MAX_EGRESS_ROW_REFS);
    let by = format!("account:{account}");
    json!({ "refs": refs, "refCount": ref_count, "by": by, "bytes": bytes })
}

impl Node {
    /// Whether the release `app_id` runs from `bundle` declares `bytes.egress`.
    pub(crate) fn declares_bytes_egress(&self, app_id: &str, bundle: &str) -> bool {
        self.authoritative_app(app_id)
            .is_some_and(|app| self.release_declares_egress(&app, bundle))
    }

    fn release_declares_egress(&self, app: &AppRecord, bundle: &str) -> bool {
        app.bundle == bundle && self.sys(|s| s.declares_bytes_egress(app.release.as_ref()))
    }

    /// The app's bytes egress switch and, with `log`, its log, as its leader holds them.
    pub(crate) async fn bytes_egress_strong(
        &self,
        app: &AppRecord,
        log: bool,
    ) -> Result<EgressState, ApiError> {
        if let Some(g) = self.hosted(&app.app_id) {
            if let Ok(state) = g.read_strong(|m, _| m.bytes_egress(log)).await {
                return Ok(state);
            }
        }
        let body = json!({ "app": app.app_id, "strong": true, "egress": true, "log": log });
        for id in &app.replicas {
            let Some(addr) = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone())) else {
                continue;
            };
            let Ok(v) = self.peer_forward(&addr, "internal/storage", &body).await else {
                continue;
            };
            if let Ok(state) = serde_json::from_value(v) {
                return Ok(state);
            }
        }
        Err(ApiError::unavailable("no replica answered"))
    }

    /// Whether the release running `bundle` declares `bytes.egress` and the owner's switch is on
    /// under the app's current `egress_epoch` (`on_under`: the one it is on under).
    pub(crate) fn egress_open(&self, app_id: &str, bundle: &str, on_under: Option<u64>) -> bool {
        self.authoritative_app(app_id).is_some_and(|app| {
            on_under == Some(app.egress_epoch) && self.release_declares_egress(&app, bundle)
        })
    }

    /// [`Self::egress_open`] as this node's own replica holds the switch, with no leader read;
    /// `None` when this node holds no replica.
    pub(crate) fn egress_open_here(&self, app: &AppRecord) -> Option<bool> {
        let g = self.hosted(&app.app_id)?;
        let state = g.read_local(|m, _| m.bytes_egress(false));
        Some(self.egress_open(&app.app_id, &app.bundle, state.on_under()))
    }

    /// [`Self::egress_open`] as the app's leader and a caught-up system state hold it; `503`
    /// when either cannot be read, which is not an answer of off.
    pub(crate) async fn egress_open_now(&self, app: &AppRecord) -> Result<bool, ApiError> {
        require_caught_up(self.caught_up_within_read_wait(&app.org).await)?;
        self.egress_open_strong(app).await
    }

    /// [`Self::egress_open`] as the app's leader holds the switch; `503` when it cannot say.
    pub(crate) async fn egress_open_strong(&self, app: &AppRecord) -> Result<bool, ApiError> {
        let state = self.bytes_egress_strong(app, false).await?;
        Ok(self.egress_open(&app.app_id, &app.bundle, state.on_under()))
    }

    /// Whether this node's system state may decide egress for a logged run of `app_id` on
    /// `bundle`: a caught-up one, or any when the release declares none (closed whatever it says).
    pub(crate) async fn egress_fenced(&self, app_id: &str, bundle: &str) -> bool {
        if !self.declares_bytes_egress(app_id, bundle) {
            return true;
        }
        match self.authoritative_app(app_id).map(|a| a.org) {
            Some(org) => self.caught_up_within_read_wait(&org).await,
            None => false,
        }
    }

    /// [`Node::org_fresh_from`] for a read made now, given up on after `read_wait`: a leader
    /// whose own log is stuck answers no round at all.
    async fn caught_up_within_read_wait(&self, org: &str) -> bool {
        let fresh = self.org_fresh_from(None, org);
        tokio::time::timeout(self.config.read_wait, fresh)
            .await
            .unwrap_or(false)
    }

    /// Whether egress is open for every app of `sources`, each as [`Self::egress_open_now`] judges
    /// it: closed for one that no longer exists, `503` when one cannot be read.
    pub(crate) async fn sources_open(&self, sources: &[String]) -> Result<bool, ApiError> {
        for id in sources {
            let Some(app) = self.authoritative_app(id) else {
                return Ok(false);
            };
            if !self.egress_open_now(&app).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The apps the bytes of the files `refs` (hex) of `app` were received from, as the app's
    /// leader records them; a ref it holds no file for names none.
    pub(crate) async fn sources_of(
        &self,
        app: &AppRecord,
        refs: &[String],
    ) -> Result<Vec<String>, ApiError> {
        let mut sources = BTreeSet::new();
        for id in refs {
            let Some(raw) = parse_hex32(id) else {
                continue;
            };
            match super::files::sealed_file(self, app, &raw, |_| true).await {
                Ok((_, seal)) => sources.extend(seal.sources),
                Err(e) if e.status == 404 => {}
                Err(e) => return Err(e),
            }
        }
        Ok(sources.into_iter().collect())
    }

    /// Records an export by `account` of `refs` (hex) and `bytes` in the app's export log, as the
    /// app's leader writes it, before any byte leaves: `503` when it was not logged.
    pub(crate) async fn log_export(
        &self,
        app: &AppRecord,
        account: &str,
        refs: Vec<String>,
        bytes: u64,
    ) -> Result<(), ApiError> {
        let a = self
            .call(&CallRequest::host(
                app.app_id.clone(),
                "__exported",
                exported_args(refs, account, bytes),
                Caller::System,
            ))
            .await?;
        if a.status != Status::Ok {
            return Err(ApiError::unavailable("the export could not be logged"));
        }
        Ok(())
    }

    /// Lets a stream of `refs` (hex) and `bytes` start to a non-member `caller` once the app's
    /// leader logged it, while egress is open for the app and for each of `sources`, the apps
    /// the refs' bytes came from; otherwise `404`, `429` past the caller's starts of the minute,
    /// or `503` when it was not logged.
    pub(crate) async fn egress_stream(
        &self,
        app: &AppRecord,
        caller: &Caller,
        (refs, sources): (Vec<String>, &[String]),
        bytes: u64,
    ) -> Result<(), ApiError> {
        self.egress_release(app, caller, (refs, sources), bytes, true)
            .await
    }

    /// Whether a call by `req`'s caller is one whose opened files are logged: a client outside
    /// the organization or on the app's own page.
    pub(crate) fn call_is_logged(&self, app: &AppRecord, req: &CallRequest) -> bool {
        let client = matches!(
            req.caller,
            Caller::Account { .. }
                | Caller::ApiKey { .. }
                | Caller::Visitor { .. }
                | Caller::Public
        );
        client && (req.own_page || !may_handle_files(self, app, req.caller.account()))
    }

    /// The row a call's entry carries for the files its run opened (hex id and size), when the
    /// caller is outside the organization or on the app's own page; none for any other caller
    /// and for a run that opened nothing.
    pub(crate) fn egressed_by_call(
        &self,
        app: &AppRecord,
        req: &CallRequest,
        opened: &[(String, u64)],
    ) -> Option<Egressed> {
        if opened.is_empty() || !self.call_is_logged(app, req) {
            return None;
        }
        let ref_count = opened.len() as u64;
        let refs = (opened.iter().take(MAX_EGRESS_ROW_REFS))
            .map(|(id, _)| id.clone())
            .collect();
        let bytes = (opened.iter()).fold(0, |sum: u64, (_, size)| sum.saturating_add(*size));
        Some(Egressed {
            refs,
            ref_count,
            bytes,
        })
    }

    /// Logs the files a view's run for `caller` opened (hex id and size) before its answer goes
    /// out, when the caller is outside the organization or on the app's own page (`own_page`);
    /// any other caller, and a run that opened nothing, passes. `limited` counts it among the
    /// caller's starts of the minute.
    pub(crate) async fn egress_reads(
        &self,
        app_id: &str,
        caller: &Caller,
        own_page: bool,
        opened: &[(String, u64)],
        limited: bool,
    ) -> Result<(), ApiError> {
        let Some((app, refs, bytes)) = self.egress_files(app_id, caller, own_page, opened).await?
        else {
            return Ok(());
        };
        let sources = self.sources_of(&app, &refs).await?;
        self.egress_release(&app, caller, (refs, &sources), bytes, limited)
            .await
    }

    /// Judges again, after its entry committed, a call's answer that opened files for a caller
    /// outside the organization: it goes only when the entry carries the row and egress is still
    /// open for the app and the apps its files came from; nothing is logged or counted.
    pub(crate) async fn egress_recheck(
        &self,
        app_id: &str,
        caller: &Caller,
        own_page: bool,
        opened: &Opened,
    ) -> Result<(), ApiError> {
        #[cfg(feature = "testing")]
        crate::testing::park_call_answer(&self.config.data_dir).await;
        let Some(sources) = &opened.from else {
            return Ok(());
        };
        let Some(app) = self.egress_gate(app_id, caller, own_page).await? else {
            return Ok(());
        };
        if !opened.logged
            || !self.egress_open_now(&app).await?
            || !self.sources_open(sources).await?
        {
            return Err(ApiError::not_found("no such stream"));
        }
        Ok(())
    }

    /// The app, hex refs and total size of `opened` when `caller` needs them logged to receive
    /// them, after a caught-up read of the organization; none when it needs nothing.
    async fn egress_files(
        &self,
        app_id: &str,
        caller: &Caller,
        own_page: bool,
        opened: &[(String, u64)],
    ) -> Result<Option<(AppRecord, Vec<String>, u64)>, ApiError> {
        if opened.is_empty() {
            return Ok(None);
        }
        let Some(app) = self.egress_gate(app_id, caller, own_page).await? else {
            return Ok(None);
        };
        let refs: Vec<String> = opened.iter().map(|(id, _)| id.clone()).collect();
        let bytes = opened
            .iter()
            .fold(0, |sum: u64, (_, size)| sum.saturating_add(*size));
        Ok(Some((app, refs, bytes)))
    }

    /// The app, when `caller` needs what it received logged and judged: a client outside the
    /// organization or on the app's own page, after a caught-up read of the organization.
    async fn egress_gate(
        &self,
        app_id: &str,
        caller: &Caller,
        own_page: bool,
    ) -> Result<Option<AppRecord>, ApiError> {
        let client = matches!(
            caller,
            Caller::Account { .. }
                | Caller::ApiKey { .. }
                | Caller::Visitor { .. }
                | Caller::Public
        );
        if !client {
            return Ok(None);
        }
        let app = self.app(app_id).await?;
        require_caught_up(self.org_fresh(&app.org).await)?;
        if !own_page && may_handle_files(self, &app, caller.account()) {
            return Ok(None);
        }
        Ok(Some(app))
    }

    /// `429` when `caller` has no start of the minute left on `app_id`, taking none.
    pub(crate) fn check_egress_start(&self, app_id: &str, caller: &Caller) -> Result<(), ApiError> {
        self.api_limits
            .egress_start_left(app_id, &named(caller))
            .map_err(too_many_starts)
    }

    /// Counts a start by `caller` among its starts of the minute on `app_id`; `429` past them.
    pub(crate) fn charge_egress_start(
        &self,
        app_id: &str,
        caller: &Caller,
    ) -> Result<(), ApiError> {
        let per_minute = tuned!(
            self,
            EGRESS_STARTS,
            self.sys(|s| s.quotas.max_egress_starts_per_minute)
        );
        self.api_limits
            .egress_start(app_id, &named(caller), per_minute)
            .map_err(too_many_starts)
    }

    async fn egress_release(
        &self,
        app: &AppRecord,
        caller: &Caller,
        (refs, sources): (Vec<String>, &[String]),
        bytes: u64,
        limited: bool,
    ) -> Result<(), ApiError> {
        if !self.egress_open_now(app).await? || !self.sources_open(sources).await? {
            return Err(ApiError::not_found("no such stream"));
        }
        if limited {
            self.charge_egress_start(&app.app_id, caller)?;
        }
        let by = named(caller);
        #[cfg(feature = "testing")]
        if crate::testing::EGRESS_LOG_FAILS.update(&self.config.data_dir, |n| {
            let hit = *n > 0;
            *n = n.saturating_sub(1);
            hit
        }) == Some(true)
        {
            return Err(ApiError::unavailable("the stream could not be logged"));
        }
        let a = self
            .call(&CallRequest::host(
                app.app_id.clone(),
                "__egressed",
                json!({ "refs": refs, "by": by, "bytes": bytes }),
                Caller::System,
            ))
            .await?;
        if a.status != Status::Ok {
            return Err(ApiError::unavailable("the stream could not be logged"));
        }
        Ok(())
    }
}

fn too_many_starts(retry_after: u32) -> ApiError {
    ApiError::new(
        429,
        "RATE_LIMITED",
        "this caller has started too many streams of this app's files; try again later",
    )
    .with_retry_after(retry_after)
}

#[cfg(test)]
mod tests;
