//! The owner's switch of an app's bytes egress, and its log
//! ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)).
//!
//! - `POST /apps/{app}/egress/bytes`: the instance's owner or an admin of its organization
//!   turns it on (`{ on: true }`) or off, with a passkey either way. A new install starts off.
//! - `GET /apps/{app}/egress/bytes`: they read the switch and whether the release declares it;
//!   a member of the organization reads only whether it is on. The app's own page reads it for
//!   its package's instances, with `canChange` saying whether to offer the change, and asks for the change
//!   on the consent page (`setBytesEgress`), which runs [`set_bytes_egress`] as the person.
//! - `GET /apps/{app}/egress/bytes/log`: they read the log of every stream to a caller outside
//!   the owner, the organization's members and the callers the instance's grants admit.
//!
//! A caller inside the instance streams with no declaration and no switch, on the app's own page
//! too, and is neither logged nor limited.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, timeout_at, Instant};

use super::files::Logged;
use super::{
    consent, grants_admit, holder, inside_app, manages_app, may_handle_files, person, reaches,
    ApiResult, ConfirmBody, Principal, Reach, FEATURE_NOT_ACTIVE,
};
use crate::app::Status;
use crate::component::blobs::{
    EgressRow, EgressState, EgressSwitch, EgressTotals, MAX_EGRESS_ROW_REFS,
};
use crate::component::{parse_hex32, Egressed};
use crate::error::ApiError;
use crate::node::{require_caught_up, CallRequest, Node, Opened};
use crate::system::cluster_version::Feature;
use crate::types::{AppRecord, Caller};

const NOT_DECLARED: &str = "BYTES_EGRESS_NOT_DECLARED";
pub(crate) const EGRESS_UNCONFIRMED: &str = "EGRESS_UNCONFIRMED"; // a view whose switch could not be confirmed
const EGRESS_RECHECK: Duration = Duration::from_millis(250); // how often a non-member's stream asks if egress is still on
const EGRESS_GRACE: Duration = Duration::from_secs(5); // how long a stream goes on without a confirmation
const TURNED_OFF: &str = "public file links were turned off"; // why a stream is cut
const UNCONFIRMED: &str = "public file links could not be confirmed"; // the same, for want of an answer
const SETS: &str = "sets its public file links"; // finishes "only the app's owner or an admin ..."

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
    /// Whether callers outside the instance's grants may receive the app's bytes: declared and on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on: Option<bool>,
    /// The switch as last set; none while it never was (off), and none for a member.
    switch: Option<EgressSwitch>,
    /// Whether the caller may change the switch (the app's owner or an admin of its organization).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    can_change: Option<bool>,
}

/// What `GET /apps/{app}/egress/bytes/log` and `GET /apps/{app}/export/log` answer.
#[derive(Debug, Serialize, Deserialize)]
pub struct BytesEgressLog {
    /// A page of the newest rows, oldest first.
    pub(super) items: Vec<EgressRow>,
    pub(super) next: Option<String>,
    /// Streams and bytes ever logged, which trimming the rows does not lower.
    pub(super) totals: EgressTotals,
}

impl BytesEgressLog {
    /// The page of `rows` (by `seq`) after the cursor `after`.
    pub(super) fn page(
        rows: Vec<EgressRow>,
        totals: EgressTotals,
        after: Option<&str>,
        limit: usize,
    ) -> Self {
        let (items, next) =
            crate::report::page_of(rows, after, limit, |r| format!("{:020}", r.seq));
        Self {
            items,
            next,
            totals,
        }
    }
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
    permitted(node, headers, app_id, what, manages_app).await
}

/// [`manager`], or a member of a joint account that manages the app: what each of them may read
/// alone.
pub(super) async fn overseer(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    what: &str,
) -> Result<(super::Principal, AppRecord), ApiError> {
    permitted(node, headers, app_id, what, |node, app, account| {
        manages_app(node, app, account) || super::joint::shares_management(node, app, account)
    })
    .await
}

/// [`manager`] for a caller already known: the consent page's principal on the node's account
/// page ([`crate::account_page`]).
pub(super) async fn manager_as(
    node: &Node,
    p: &Principal,
    app_id: &str,
    what: &str,
) -> Result<AppRecord, ApiError> {
    let app = files_app(node, p, app_id).await?;
    admit(node, p, app, what, manages_app).await
}

/// [`manager`] with the rule `may` in place of "manages the app".
async fn permitted(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    what: &str,
    may: fn(&Node, &AppRecord, Option<&str>) -> bool,
) -> Result<(Principal, AppRecord), ApiError> {
    let p = holder(node, headers).await?;
    let app = files_app(node, &p, app_id).await?;
    let app = admit(node, &p, app, what, may).await?;
    Ok((p, app))
}

/// The instance `p` may name, as a component app: another package's instance of any kind is
/// `404` before the kind is judged, so a bound session learns nothing past a missing one.
async fn files_app(node: &Node, p: &Principal, app_id: &str) -> Result<AppRecord, ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    p.within(node, &app)?;
    crate::types::require_files_app(&app)?;
    Ok(app)
}

/// `app` when `p` reaches it and `may` holds of its account, else refused as for an app they
/// cannot see.
async fn admit(
    node: &Node,
    p: &Principal,
    app: AppRecord,
    what: &str,
    may: fn(&Node, &AppRecord, Option<&str>) -> bool,
) -> Result<AppRecord, ApiError> {
    let app = node.app_caught_up(&app.app_id, p.sys_index).await?;
    if !may(node, &app, p.caller.account()) {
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
    Ok(app)
}

fn require_declared(node: &Node, app: &AppRecord) -> Result<(), ApiError> {
    if node.declares_bytes_egress(&app.app_id, &app.bundle) {
        return Ok(());
    }
    Err(ApiError::new(
        409,
        NOT_DECLARED,
        "the app's release does not declare bytes.egress, so public file links cannot be allowed",
    ))
}

/// The app, when `p` may turn its bytes egress `on` as the route judges it: the owner or an
/// admin, a release that declares it for `on`, and an instance `p`'s session reaches. The
/// consent page asks it before the sheet, so nobody approves what the route would refuse.
pub(crate) async fn may_set_bytes_egress(
    node: &Node,
    p: &Principal,
    app_id: &str,
    on: bool,
) -> Result<AppRecord, ApiError> {
    let app = files_app(node, p, app_id).await?;
    let app = admit(node, p, app, SETS, manages_app).await?;
    if on {
        require_declared(node, &app)?;
    }
    Ok(app)
}

/// Turn the app's bytes egress on or off as `p`, judged on fresh state, with a passkey over `{ on }`.
pub(crate) async fn set_bytes_egress(
    node: &Node,
    p: &Principal,
    app_id: &str,
    on: bool,
    confirm: Option<ConfirmBody>,
) -> ApiResult<Json<Logged>> {
    let app = may_set_bytes_egress(node, p, app_id, on).await?;
    write_switch(node, p, &app, on, confirm).await
}

async fn write_switch(
    node: &Node,
    p: &Principal,
    app: &AppRecord,
    on: bool,
    confirm: Option<ConfirmBody>,
) -> ApiResult<Json<Logged>> {
    let account = p.account()?;
    let _consent = consent(
        node,
        p,
        &app.app_id,
        "__bytes_egress",
        &json!({ "on": on }),
        confirm,
    )
    .await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__bytes_egress",
                json!({ "on": on, "by": format!("account:{account}"), "epoch": app.egress_epoch }),
                p.caller.clone(),
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::unavailable("the switch could not be logged"));
    }
    Ok(Json(Logged { index: a.index }))
}

/// Turn the app's bytes egress on or off: its owner or an admin, with a passkey over `{ on }`.
pub(super) async fn bytes_egress_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<EgressBody>,
) -> ApiResult<Json<Logged>> {
    let (p, app) = manager(&node, &headers, &app_id, SETS).await?;
    if body.on {
        require_declared(&node, &app)?;
    }
    write_switch(&node, &p, &app, body.on, body.confirm).await
}

/// Whether `account` manages `app`, or is a member of its organization that its grants reach.
fn reads_switch(node: &Node, app: &AppRecord, account: Option<&str>) -> bool {
    manages_app(node, app, account)
        || (may_handle_files(node, app, account) && reaches(node, app, account, None))
}

/// Whether callers outside the instance's grants may receive the app's bytes (`on`), for the
/// owner, admins and members, who stream regardless; the switch itself only for the owner and
/// admins. A session on the app's own page reads its package's instances.
pub(super) async fn bytes_egress_read(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BytesEgress>> {
    let p = person(&node, &headers).await?;
    let app = files_app(&node, &p, &app_id).await?;
    let what = "or a member it admits reads its public file links";
    let app = admit(&node, &p, app, what, reads_switch).await?;
    let state = node.bytes_egress_strong(&app, false).await?;
    let on = node.egress_open(&app.app_id, &app.bundle, state.on_under());
    let switch = state.switch.map(|s| EgressSwitch { on, ..s });
    let can_change = manages_app(&node, &app, p.caller.account());
    Ok(Json(BytesEgress {
        declared: node.declares_bytes_egress(&app.app_id, &app.bundle),
        on: Some(on),
        switch: can_change.then_some(switch).flatten(),
        can_change: Some(can_change),
    }))
}

/// The egress log, for the app's owner and admins.
pub(super) async fn bytes_egress_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<super::PageQuery>,
) -> ApiResult<Json<BytesEgressLog>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let (_p, app) = manager(&node, &headers, &app_id, "reads its public file links log").await?;
    let EgressState { rows, totals, .. } = node.bytes_egress_strong(&app, true).await?;
    Ok(Json(BytesEgressLog::page(
        rows,
        totals,
        after.as_deref(),
        limit,
    )))
}

/// A stream asking whether egress is still open for its app (unless the caller is `inside`) and
/// for the apps its bytes came from.
pub(crate) struct EgressWatch {
    app: AppRecord,
    sources: Vec<String>,
    inside: bool,
    answers: Answers,
}

impl EgressWatch {
    /// A watch of a stream whose egress was last asked about at `asked`.
    pub(crate) fn new(app: AppRecord, sources: Vec<String>, inside: bool, asked: Instant) -> Self {
        Self {
            app,
            sources,
            inside,
            answers: Answers::since(asked),
        }
    }

    /// Whether the stream may send on, else why it is cut. After a pause longer than the
    /// access-check lease it waits for an answer.
    pub(crate) async fn keep(&mut self, node: &Arc<Node>) -> Result<(), &'static str> {
        let grace = tuned!(node, EGRESS_GRACE, EGRESS_GRACE);
        let (app, sources, inside) = (&self.app, &self.sources, self.inside);
        let ask = || {
            let (node, app, sources) = (Arc::clone(node), app.clone(), sources.clone());
            async move {
                Ok((inside || node.egress_open_now(&app).await?)
                    && node.sources_open(&sources).await?)
            }
        };
        let kept = (self.answers)
            .keep(node.config.sys_read_lease, grace, ask)
            .await;
        #[cfg(feature = "testing")]
        if kept == Err(UNCONFIRMED) {
            crate::testing::note_egress_unconfirmed_cut(&node.config.data_dir);
        }
        kept
    }
}

/// The answers a stream had to whether its egress is open: a definite no cuts it at once, a check
/// that cannot be answered only once none was for the grace.
struct Answers {
    confirmed: Instant, // when the last yes was asked for, which may be long before it was read
    asked: Instant,
    judged: Instant,
    check: Option<JoinHandle<Result<bool, ApiError>>>,
}

impl Answers {
    fn since(asked: Instant) -> Self {
        Self {
            confirmed: asked,
            asked,
            judged: asked,
            check: None,
        }
    }

    /// Whether a stream may send on, asking off its send loop; one last judged `lease` ago or
    /// longer sends nothing before an answer asked for now.
    async fn keep<F, A>(
        &mut self,
        lease: Duration,
        grace: Duration,
        ask: F,
    ) -> Result<(), &'static str>
    where
        F: Fn() -> A,
        A: Future<Output = Result<bool, ApiError>> + Send + 'static,
    {
        if self.judged.elapsed() >= lease {
            self.ask_anew(grace, ask).await?;
        } else {
            self.ask_beside(grace, ask).await?;
        }
        self.judged = Instant::now();
        Ok(())
    }

    async fn ask_beside<F, A>(&mut self, grace: Duration, ask: F) -> Result<(), &'static str>
    where
        F: Fn() -> A,
        A: Future<Output = Result<bool, ApiError>> + Send + 'static,
    {
        if let Some(check) = self.check.take_if(|check| check.is_finished()) {
            match check.await {
                Ok(Ok(false)) => return Err(TURNED_OFF),
                Ok(Ok(true)) => self.confirmed = self.asked,
                Ok(Err(_)) | Err(_) => {}
            }
        }
        if self.check.is_none() && self.asked.elapsed() >= EGRESS_RECHECK {
            self.asked = Instant::now();
            self.check = Some(tokio::spawn(ask()));
        }
        if self.confirmed.elapsed() >= grace {
            return Err(UNCONFIRMED);
        }
        Ok(())
    }

    /// Waits for an answer for at most the grace, however long ago the last yes was.
    async fn ask_anew<F, A>(&mut self, grace: Duration, ask: F) -> Result<(), &'static str>
    where
        F: Fn() -> A,
        A: Future<Output = Result<bool, ApiError>>,
    {
        self.check = None;
        let until = Instant::now() + grace;
        let answered = async {
            loop {
                self.asked = Instant::now();
                if let Ok(open) = ask().await {
                    return open;
                }
                sleep_until(self.asked + EGRESS_RECHECK).await;
            }
        };
        match timeout_at(until, answered).await {
            Ok(true) => {
                self.confirmed = self.asked;
                Ok(())
            }
            Ok(false) => Err(TURNED_OFF),
            Err(_) => Err(UNCONFIRMED),
        }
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
fn exported_args(
    mut refs: Vec<String>,
    account: &str,
    bytes: u64,
    whole: bool,
) -> serde_json::Value {
    let ref_count = refs.len();
    refs.truncate(MAX_EGRESS_ROW_REFS);
    let by = format!("account:{account}");
    json!({ "refs": refs, "refCount": ref_count, "whole": whole, "by": by, "bytes": bytes })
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
        // Without a copy of the organization, its epoch is judged by a replica that has one.
        let judges = !self.reads_org_remotely(&app.org);
        if let Some(g) = self.hosted(&app.app_id).filter(|_| judges) {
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

    /// Turns the switch of `state` off unless it was set under the epoch the app's organization has
    /// for it: the node asking may hold no copy of that organization to judge it on.
    pub(crate) async fn judge_switch(
        &self,
        app_id: &str,
        state: &mut EgressState,
    ) -> Result<(), ApiError> {
        if let Some(switch) = state.switch.as_mut().filter(|s| s.on) {
            let fresh = self.app_caught_up(app_id, None);
            let app = tokio::time::timeout(self.config.read_wait, fresh)
                .await
                .map_err(|_| {
                    ApiError::unavailable("the organization did not catch up in time")
                })??;
            switch.on = app.egress_epoch == switch.epoch;
        }
        Ok(())
    }

    /// Whether the release running `bundle` declares `bytes.egress` and the owner's switch is on
    /// under the app's current `egress_epoch` (`on_under`: the one it is on under).
    pub(crate) fn egress_open(&self, app_id: &str, bundle: &str, on_under: Option<u64>) -> bool {
        self.authoritative_app(app_id).is_some_and(|app| {
            on_under == Some(app.egress_epoch) && self.release_declares_egress(&app, bundle)
        })
    }

    /// [`Self::egress_open`] as this node's own replica holds the switch, with no leader read;
    /// `None` when this node has no copy of the app to read it from.
    pub(crate) fn egress_open_here(&self, app: &AppRecord) -> Option<bool> {
        let g = self.replica_group(app)?;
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

    /// [`Node::egress_open_strong`] of app `app_id`. Tests only.
    #[cfg(feature = "testing")]
    pub async fn egress_open_for_test(&self, app_id: &str) -> Result<bool, ApiError> {
        self.egress_open_strong(&self.app(app_id).await?).await
    }

    /// `503` unless root and `app`'s organization are caught up and the app still belongs to
    /// that organization: a move that landed during the wait is not judged on the old one.
    pub(crate) async fn caught_up_in_org(&self, app: &AppRecord) -> Result<(), ApiError> {
        require_caught_up(self.org_fresh_from(None, &app.org).await)?;
        let moved = (self.authoritative_app(&app.app_id)).is_some_and(|now| now.org != app.org);
        require_caught_up(!moved)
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
    pub(crate) async fn caught_up_within_read_wait(&self, org: &str) -> bool {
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

    /// Records an export by `account` of `refs` (hex) and `bytes` (`whole`: of the whole app) in the app's export log, as the
    /// app's leader writes it, before any byte leaves: `503` when it was not logged.
    pub(crate) async fn log_export(
        &self,
        app: &AppRecord,
        account: &str,
        refs: Vec<String>,
        bytes: u64,
        whole: bool,
    ) -> Result<(), ApiError> {
        let args = exported_args(refs, account, bytes, whole);
        let req = CallRequest::host(app.app_id.clone(), "__exported", args, Caller::System);
        let a = self.call(&self.as_far_as_here(app, req)).await?;
        if a.status != Status::Ok {
            return Err(ApiError::unavailable("the export could not be logged"));
        }
        Ok(())
    }

    /// Lets a stream of `refs` (hex) and `bytes` start to an outside `caller` once the app's
    /// leader logged it, while egress is open for the app ([`Self::egress_open_now`]) and for
    /// each of `sources`, the apps the refs' bytes came from; an `inside` caller needs only the
    /// sources, and is neither logged nor limited. Otherwise `404`, `429` past the caller's
    /// starts of the minute, or `503` when it was not logged.
    pub(crate) async fn egress_stream(
        &self,
        app: &AppRecord,
        caller: &Caller,
        (refs, sources): (Vec<String>, &[String]),
        bytes: u64,
        inside: bool,
    ) -> Result<(), ApiError> {
        if (!inside && !self.egress_open_now(app).await?) || !self.sources_open(sources).await? {
            return Err(ApiError::not_found("no such stream"));
        }
        if inside {
            return Ok(());
        }
        self.egress_log(app, caller, refs, bytes, true).await
    }

    /// Whether a call by `req`'s caller is one whose opened files are logged: a client the
    /// organization and the instance's grants do not make inside.
    pub(crate) fn call_is_logged(&self, app: &AppRecord, req: &CallRequest) -> bool {
        let client = matches!(
            req.caller,
            Caller::Account { .. }
                | Caller::ApiKey { .. }
                | Caller::Visitor { .. }
                | Caller::Public
        );
        client && !inside_app(self, app, req.caller.account(), req.site.as_ref())
    }

    /// The row a call's entry carries for the files its run opened (hex id and size), when the
    /// caller is outside; none for any other caller and for a run that opened nothing.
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
    /// out, when the caller is outside; an inside caller passes only while the apps its files came
    /// from have egress open (the owner and members off an app page skip that), and is not
    /// logged. Any other caller, and a run that opened nothing, passes.
    /// `limited` counts it among the caller's starts of the minute.
    pub(crate) async fn egress_reads(
        &self,
        app_id: &str,
        caller: &Caller,
        via: &Reach,
        opened: &[(String, u64)],
        limited: bool,
    ) -> Result<(), ApiError> {
        let Some((app, inside, refs, bytes)) =
            self.egress_files(app_id, caller, via, opened).await?
        else {
            return Ok(());
        };
        let sources = self.sources_of(&app, &refs).await?;
        if (!inside && !self.egress_open_now(&app).await?) || !self.sources_open(&sources).await? {
            return Err(ApiError::not_found("no such stream"));
        }
        if inside {
            return Ok(());
        }
        self.egress_log(&app, caller, refs, bytes, limited).await
    }

    /// Judges again, after its entry committed, a call's answer that opened files for a caller
    /// who may not handle files: it goes only when the apps its files came from have egress
    /// open and, for an outside caller, the entry carries the row and egress is open for the app;
    /// nothing is logged or counted. An answer
    /// the rules of this release did not judge (a leader or a record of the previous release)
    /// goes only when it names an empty `opened`, else `409 FEATURE_NOT_ACTIVE`. The previous
    /// release omits an empty `opened`, so its leader's answer is always refused here.
    pub(crate) async fn egress_recheck(
        &self,
        app_id: &str,
        caller: &Caller,
        via: &Reach,
        opened: &Opened,
    ) -> Result<(), ApiError> {
        #[cfg(feature = "testing")]
        crate::testing::park_call_answer(&self.config.data_dir).await;
        if !opened.judged {
            if self.egress_gate(app_id, caller, via).await?.is_none()
                || opened.files.as_ref().is_some_and(Vec::is_empty)
            {
                return Ok(());
            }
            return Err(self.unjudged_answer());
        }
        let Some(sources) = &opened.from else {
            return Ok(());
        };
        let Some((app, inside)) = self.egress_gate(app_id, caller, via).await? else {
            return Ok(());
        };
        if (!inside && (!opened.logged || !self.egress_open_now(&app).await?))
            || !self.sources_open(sources).await?
        {
            return Err(ApiError::not_found("no such stream"));
        }
        Ok(())
    }

    /// The refusal of an answer whose egress the previous release's rules judged: the cluster
    /// version's while it is not active, else a record written before it that is not replayed.
    fn unjudged_answer(&self) -> ApiError {
        let feature = Feature::CallEgressRows;
        (self.require_logged(feature).err()).unwrap_or_else(|| {
            let active = self.sys(|s| s.cluster_version.clone());
            let msg = "the saved answer predates the cluster version that logs a call's files: retry with a new idempotency key";
            ApiError::new(409, FEATURE_NOT_ACTIVE, msg).with_details(
                json!({ "feature": feature.name(), "needs": feature.since(), "active": active }),
            )
        })
    }

    /// The app, whether `caller` is inside it, and the hex refs and total size of `opened` when
    /// `caller` needs them judged to receive them, after a caught-up read of the organization;
    /// none when it needs nothing.
    async fn egress_files(
        &self,
        app_id: &str,
        caller: &Caller,
        via: &Reach,
        opened: &[(String, u64)],
    ) -> Result<Option<(AppRecord, bool, Vec<String>, u64)>, ApiError> {
        if opened.is_empty() {
            return Ok(None);
        }
        let Some((app, inside)) = self.egress_gate(app_id, caller, via).await? else {
            return Ok(None);
        };
        let refs: Vec<String> = opened.iter().map(|(id, _)| id.clone()).collect();
        let bytes = opened
            .iter()
            .fold(0, |sum: u64, (_, size)| sum.saturating_add(*size));
        Ok(Some((app, inside, refs, bytes)))
    }

    /// The app and whether `caller` is inside it, when `caller` is a client other than the owner
    /// or a member off an app page (`via`), after a caught-up read of root and of the organization.
    async fn egress_gate(
        &self,
        app_id: &str,
        caller: &Caller,
        via: &Reach,
    ) -> Result<Option<(AppRecord, bool)>, ApiError> {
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
        self.caught_up_in_org(&app).await?;
        let member = may_handle_files(self, &app, caller.account());
        if member && !via.page {
            return Ok(None);
        }
        let inside = member || grants_admit(self, &app, caller.account(), via.site.as_ref());
        Ok(Some((app, inside)))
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
            self.sys(|s| s.fleet.quotas.max_egress_starts_per_minute)
        );
        self.api_limits
            .egress_start(app_id, &named(caller), per_minute)
            .map_err(too_many_starts)
    }

    /// Counts a release of `refs` and `bytes` to `caller` among its starts of the minute when
    /// `limited` (`429` past them) and has the app's leader log it (`503` when it was not).
    async fn egress_log(
        &self,
        app: &AppRecord,
        caller: &Caller,
        refs: Vec<String>,
        bytes: u64,
        limited: bool,
    ) -> Result<(), ApiError> {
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
        let args = json!({ "refs": refs, "by": by, "bytes": bytes });
        let req = CallRequest::host(app.app_id.clone(), "__egressed", args, Caller::System);
        let a = self.call(&self.as_far_as_here(app, req)).await?;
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
