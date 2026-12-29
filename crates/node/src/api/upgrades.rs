//! The API's routes for app upgrades and upgrade runs.

use std::future::Future;
use std::pin::Pin;

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use crate::node::restore::APP_RESTORING;
use crate::node::{run_upgraded, RUN_UPGRADED};

const MOVED_MEANWHILE: &str = "the app was moved to a new group meanwhile; try again";
const BEHIND: u16 = 503; // a node or group that is behind: passing, never the release's failure
const MAX_RUN_WAIT: Duration = Duration::from_secs(30); // between two passes of a run
const RUN_RETRY_FOR: Duration = Duration::from_secs(120); // a pass begun later is a run's last

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpgradeBody {
    /// A bundle hash, or a `version` of the app's package (or another `package`).
    #[serde(default)]
    pub(crate) bundle: Option<String>,
    #[serde(default)]
    pub(crate) package: Option<String>,
    #[serde(default)]
    pub(crate) version: Option<String>,
    #[serde(default)]
    pub(crate) service: Option<String>,
    /// The owner's passkey approval of this exact upgrade (412 asks for it).
    #[serde(default)]
    pub(crate) confirm: Option<ConfirmBody>,
    /// The bundle's migration export, if the state shape changed.
    #[serde(default)]
    pub(crate) migrate: Option<String>,
    /// The owner's move of a pinned instance to a release of another package: it stays pinned,
    /// now to that package, and never moves back. The passkey statement names the target.
    #[serde(default)]
    pub(crate) move_lineage: bool,
    /// Upgrade as this joint account, of which the caller is a member.
    #[serde(default)]
    pub(crate) joint_account: Option<String>,
    /// Upgrade even where no restore point can be taken: there is no undo then.
    #[serde(default)]
    pub(crate) without_restore_point: bool,
}

/// The class of `app_id`'s move to `release` alone (its members staying where they are),
/// as `UpgradeApp` carries it: `None` for a raw bundle, a release of another package than
/// the one it runs, or one the classifier could not read, which every rule takes as red.
pub(crate) async fn move_class(
    node: &Node,
    app_id: &str,
    release: Option<&PackageRef>,
) -> Option<crate::types::UpgradeClass> {
    class_of(node, app_id, release, (false, true)).await
}

/// [`move_class`] as the classifier's whole verdict, with what the log does not keep
/// (`removed_methods`), for the leader's updates on their own.
pub(crate) async fn move_verdict(
    node: &Node,
    app_id: &str,
    release: Option<&PackageRef>,
) -> Option<calimero_bundle::update::Classification> {
    verdict_of(node, app_id, release, (false, true)).await
}

/// A run's `UpgradeApp` class: the whole unit's for a unit's instance (it creates no member), as
/// [`crate::system::SystemState::run_update_gate`] judges it; else [`move_class`].
async fn run_class(
    node: &Node,
    app_id: &str,
    release: Option<&PackageRef>,
    run: Option<&str>,
) -> Option<crate::types::UpgradeClass> {
    let whole_unit = node.sys(|s| s.is_unit_instance(run, app_id));
    class_of(node, app_id, release, (whole_unit, false)).await
}

/// [`move_class`], or with `whole_unit` the class of the unit's move (`upgrade-unit`); with
/// `creates`, counting the members it creates (`egress::update`).
async fn class_of(
    node: &Node,
    app_id: &str,
    release: Option<&PackageRef>,
    scope: (bool, bool),
) -> Option<crate::types::UpgradeClass> {
    verdict_of(node, app_id, release, scope)
        .await
        .and_then(upgrade_class)
}

/// The verdict [`class_of`] logs as a class.
async fn verdict_of(
    node: &Node,
    app_id: &str,
    release: Option<&PackageRef>,
    (whole_unit, creates): (bool, bool),
) -> Option<calimero_bundle::update::Classification> {
    let to = release?;
    let app = node.sys(|s| s.apps.records.get(app_id).cloned())?;
    // The package it runs, named by its record even once its release is uninstalled.
    let runs = node
        .release_of_app(&app)
        .map(|r| r.at)
        .or_else(|| node.sys(|s| s.running(&app).cloned()))?;
    // Another package's release is classified only as an owner's move of a pinned instance.
    let moves = runs.package != to.package;
    if moves && app.lineage.is_none() {
        return None;
    }
    let whole_unit = whole_unit && !moves;
    let scope = (whole_unit, creates);
    match crate::egress::judged_update(node, &app, (&to.package, &to.version), scope).await {
        Ok(c) => c,
        Err(e) => {
            warn!(app = %app_id, status = e.status, code = %e.code, "the upgrade was not classified");
            None
        }
    }
}

/// The classifier's verdict as the log keeps it; `None` past `MAX_CLASS_REASONS`.
pub(crate) fn upgrade_class(
    c: calimero_bundle::update::Classification,
) -> Option<crate::types::UpgradeClass> {
    (c.reasons.len() <= crate::types::MAX_CLASS_REASONS).then_some(crate::types::UpgradeClass {
        class: c.class,
        reasons: c.reasons,
    })
}

/// Why `account` may not upgrade `app`, as `UpgradeApp` would refuse it: only an owner or
/// admin of its organization does (`403`), asked before any step-up.
pub(crate) fn upgrade_refusal(
    node: &Node,
    app: &crate::types::AppRecord,
    account: &str,
) -> Option<ApiError> {
    (!node.sys_with_org(&app.org, |s, o| s.approves_upgrades_at(o, account)))
        .then(|| ApiError::forbidden(crate::system::NOT_AN_UPGRADE_APPROVER))
}

/// Why `account` may not start an upgrade run in `org`: only an owner or admin of `org`
/// does.
fn run_refusal(node: &Node, org: &str, account: &str) -> Result<(), ApiError> {
    if !node.sys_with_org(org, |s, o| s.approves_upgrades_at(o, account)) {
        return Err(ApiError::forbidden(
            "only an owner or admin of the organization approves its apps' upgrades",
        ));
    }
    Ok(())
}

async fn app_upgrade(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<UpgradeBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    // An upgrade key upgrades here and nowhere else; any other credential
    // is a passkey session's, as before.
    let p = credential(&node, &headers)
        .await?
        .ok_or_else(|| ApiError::unauthenticated("sign in first"))?;
    if p.upgrade_key() {
        // Refuses a `jointAccount` rather than ignoring it.
        let p = joint::as_joint(&node, p, body.joint_account.as_deref())?;
        let key = bearer(&headers).unwrap_or_default();
        return boxed(|| upgrade_app(&node, &p, app_id, body, Some(key))).await;
    }
    let p = holder(&node, &headers).await?;
    let p = joint::as_joint(&node, p, body.joint_account.as_deref())?;
    boxed(|| upgrade_app(&node, &p, app_id, body, None)).await
}

/// Upgrade `app_id` as `p`: the route's, and the consent page's for an
/// upgrade request.
///
/// `key` is the upgrade key `p` came with (`ApiKeyRecord::upgrades`): it
/// signs the upgrade in place of a passkey, only to a signed release of the
/// key's package; every other rule is the same.
pub(crate) async fn upgrade_app(
    node: &Node,
    p: &Principal,
    app_id: String,
    mut body: UpgradeBody,
    key: Option<&str>,
) -> ApiResult {
    let account = p.account()?;
    let scope = match key {
        Some(key) => {
            let k = p
                .api_key
                .as_ref()
                .filter(|k| k.upgrades.is_some())
                .ok_or_else(upgrade_key_only)?;
            Some((key, k))
        }
        None if p.upgrade_key() => return Err(upgrade_key_only()),
        None => None,
    };
    if let Some((_, k)) = scope {
        let package = k.upgrades.as_ref().map(|u| u.package.clone());
        if k.upgrades.as_ref().is_some_and(|u| u.app != app_id) {
            return Err(ApiError::forbidden("this API key upgrades another app"));
        }
        // A key moves its app to a signed release of its package only: a
        // raw bundle hash or another package is refused.
        if body.bundle.is_some()
            || body
                .package
                .as_ref()
                .is_some_and(|p| Some(p) != package.as_ref())
        {
            return Err(ApiError::forbidden(
                "an upgrade key upgrades only to a version of its own package",
            ));
        }
        if body.version.is_none() {
            return Err(ApiError::bad_request(
                "VERSION_REQUIRED",
                "an upgrade key names the version to upgrade to",
            ));
        }
        body.package = package;
    }
    // Who may upgrade is the system log's rule (`UpgradeApp`); asked first, so
    // a refused or failed upgrade records nothing. An upgrade is the decision of an
    // owner or admin of the app's organization (`SystemState::approves_upgrades`),
    // each with their own passkey: new code reads the app's data. An upgrade key is
    // judged the same, as its account.
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    owner_holds(node, |g| g.app_upgrades, "app upgrades")?;
    if let Some(e) = upgrade_refusal(node, &app, &account) {
        return Err(super::apps::hidden_from(node, &app, Some(&account), e));
    }
    // A version alone means the app's own package and service: the release
    // it runs, not merely one shipping its WASM; named by the record even once
    // uninstalled while another release ships its WASM.
    let current = node
        .release_of_app(&app)
        .map(|r| r.at)
        .or_else(|| app.release.clone());
    let package = body.package.clone().or_else(|| {
        // An instance from a deployment names nothing to accept its offer.
        (body.version.is_some() || app.deployment.is_some())
            .then(|| current.as_ref().map(|r| r.package.clone()))
            .flatten()
    });
    let service = body
        .service
        .clone()
        .or_else(|| current.as_ref().and_then(|r| r.service.clone()));
    // An upgrade to a release with the app's own bundle (a release that changes
    // only its frontend) is an upgrade like any other: the same authority,
    // consent and record, and the instance runs the new release after it.
    let (bundle, compute_bundle, release) = match app.deployment.as_deref() {
        // From a deployment: only to the release it offers for the instance's
        // package, whether or not the caller sees it otherwise; refused before
        // any passkey is asked for, and again where it applies.
        Some(d) => {
            let package = package
                .as_deref()
                .filter(|_| body.bundle.is_none())
                .ok_or_else(crate::node::outside_deployment)?;
            let (bundle, compute, release) = super::apps::offered_bundle(
                node,
                d,
                package,
                body.version.as_deref(),
                service.as_deref(),
            )
            .await
            .map_err(|e| {
                if e.code == "NOT_OFFERED" {
                    crate::node::outside_deployment()
                } else {
                    e
                }
            })?;
            (bundle, compute, Some(release))
        }
        None => {
            bundle_named(
                node,
                body.bundle.clone(),
                package.as_deref(),
                body.version.as_deref(),
                service.as_deref(),
                (&account, Some(&app.org)),
                Via::Account,
            )
            .await?
        }
    };
    let moving = body.move_lineage && node.sys(|s| s.leaves_lineage(&app, release.as_ref()));
    if moving && scope.is_some() {
        return Err(ApiError::forbidden(
            "an upgrade key does not move an instance to another lineage",
        ));
    }
    let lineage_class = if moving {
        node.require_features(&[crate::system::cluster_version::Feature::LineageMove])
            .await?;
        move_class(node, &app_id, release.as_ref()).await
    } else {
        None
    };
    if let Err(why) = node.sys(|s| {
        s.within_deployment(&app, release.as_ref(), None)?;
        s.lineage_after(&app, release.as_ref(), moving, lineage_class.as_ref())
            .map(|_| ())
    }) {
        return Err(crate::node::rejected(why));
    }
    let may = || {
        node.sys(|s| {
            s.upgrades_outside_offers(
                &app,
                &account,
                release.as_ref(),
                &bundle,
                command_time(node),
            )
        })
    };
    if !may() {
        crate::node::require_caught_up(node.sys_fresh().await)?;
        if !may() {
            return Err(crate::node::not_a_deployer());
        }
    }
    if !node.sys(|s| s.packages.bundles.contains_key(&bundle)) {
        return Err(crate::node::rejected("unknown bundle"));
    }
    refuse_off_unit_range(node, &app, release.as_ref()).await?;
    let now = command_time(node);
    if !node.sys(|s| {
        let to = s.governing(release.as_ref(), &bundle, now);
        s.upgrade_keeps_authority(s.governing_release(&app), to)
    }) {
        return Err(ApiError::forbidden(
            "an app whose owner upgrades it is not moved to a release its publisher upgrades",
        ));
    }
    refuse_stalled(node, &app, &bundle, release.as_ref(), now)?;
    // Before the passkey is asked for: an upgrade no replica could run is
    // refused the same way after it (`run_upgrade`).
    node.require_runtime(
        &app.replicas,
        release.as_ref(),
        &bundle,
        &release_label(release.as_ref(), &bundle),
    )
    .await?;
    // What the publisher signed for the target: the WASM hash alone would let
    // another manifest (other outbound prefixes, frontend origins) under the
    // same version and WASM pass for the one approved.
    let manifest = crate::consent_page::target_manifest_hash(
        node,
        release
            .as_ref()
            .map(|r| (r.package.as_str(), r.version.as_str())),
        &bundle,
    )
    .await?;
    let class = move_class(node, &app_id, release.as_ref()).await;
    if let Err(why) = node.sys(|s| {
        s.update_gate(
            &app,
            release.as_ref(),
            class.as_ref(),
            &BTreeMap::new(),
            &account,
            now,
        )
    }) {
        return Err(crate::node::rejected(why));
    }
    let adds = adds_to(node, &app, release.as_ref()).await?;
    if scope.is_some() && !adds.is_empty() {
        return Err(ApiError::forbidden(
            "an upgrade key does not create the apps a release uses: upgrade with a passkey",
        ));
    }
    if p.joint_member.is_some() && !adds.is_empty() {
        return Err(ApiError::forbidden(
            "a joint account does not create the apps a release uses",
        ));
    }
    if let Some(to) = release.as_ref() {
        let _created = super::apps::judge_adds(node, &app, to, &adds).await?;
    }
    let mut args = json!({ "bundle": bundle, "migrate": body.migrate, "manifest": manifest });
    if p.joint_member.is_some() {
        args["release"] = json!(release);
        args["compute"] = json!(compute_bundle);
        if body.without_restore_point {
            args["withoutRestorePoint"] = json!(true);
        }
    }
    if !adds.is_empty() {
        args["adds"] = adds_json(&adds);
    }
    if moving {
        args["moveLineage"] = release
            .as_ref()
            .and_then(|r| node.sys(|s| s.lineage_move_args(r)))
            .unwrap_or_default();
    }
    let consent = match scope {
        // The upgrade key's own signature over this exact upgrade, judged
        // here as `authorize` judges it where it applies.
        Some((key, k)) => {
            let refused = node.sys(|s| {
                s.key_may_upgrade(k, &app_id, &bundle, command_time(node))
                    .err()
            });
            if let Some(e) = refused {
                return Err(ApiError::forbidden(e));
            }
            tracing::info!(
                app = %app_id,
                key_id = %k.key_id,
                %bundle,
                "an upgrade key upgrades its app"
            );
            let statement = crate::proof::Statement::new(&app_id, "__upgrade", &args);
            json!(crate::proof::sign_key_upgrade(key, &k.key_id, statement))
        }
        // A fresh passkey assertion over this exact upgrade, logged as consent.
        None => consent(node, p, &app_id, "__upgrade", &args, body.confirm.take()).await?,
    };
    if let Some(to) = release.as_ref().filter(|_| !adds.is_empty()) {
        let node = node
            .shared()
            .ok_or_else(|| ApiError::unavailable("the node is shutting down"))?;
        boxed(|| super::apps::add_unit_members(&node, p, &app, to, &adds)).await?;
    }
    boxed(|| {
        run_upgrade(
            node,
            app_id,
            Target {
                bundle,
                compute_bundle,
                release,
                class: (!adds.is_empty()).then_some(class),
            },
            body.migrate,
            Upgrader {
                caller: Caller::Account {
                    account: account.clone(),
                },
                actor: account,
                by_operator: false,
                consent,
                run: None,
                auto: false,
                from_release: None,
                restore_point_wait: crate::node::RESTORE_POINT_WAIT,
                without_restore_point: body.without_restore_point,
            },
        )
    })
    .await
}

/// Who is upgrading, as the directory records it.
#[derive(Clone)]
struct Upgrader {
    /// Who the migration runs as.
    caller: Caller,
    /// The account, or empty for the operator.
    actor: String,
    by_operator: bool,
    consent: Value,
    /// The organization-wide run this belongs to.
    run: Option<String>,
    /// An update applying on its own under the app's policy (`UpgradeApp::auto`), the
    /// system leader's (`node::auto_updates`): judged by the policy, not by who may.
    auto: bool,
    /// For an update on its own, the release the app ran when the pass chose it
    /// (`UpgradeFailed::from_release`).
    from_release: Option<PackageRef>,
    /// How long its restore point may take.
    restore_point_wait: std::time::Duration,
    /// It goes on where no restore point can be taken (`UpgradeBody::without_restore_point`).
    without_restore_point: bool,
}

impl Upgrader {
    fn by(&self) -> String {
        if self.by_operator {
            crate::system::OPERATOR.to_owned()
        } else {
            self.actor.clone()
        }
    }
}

/// By app, the class a run's upgrade carries where it was judged before the run began.
type Classes = BTreeMap<String, Option<crate::types::UpgradeClass>>;

/// Where an upgrade moves an app.
struct Target {
    bundle: String,
    /// The compute component of the release `bundle` is taken from.
    compute_bundle: Option<String>,
    /// The release (`AppRecord::release`); `None` for a raw upload.
    release: Option<PackageRef>,
    /// The class judged before the members the upgrade creates existed, which counts them
    /// as joining; `None`: judged when it runs.
    class: Option<Option<crate::types::UpgradeClass>>,
}

/// Run an upgrade on the app's group and, once it succeeded, record the new
/// bundle and release in the directory (where `UpgradeApp` judges who may). A
/// failure is recorded too: the app's last upgrade says why.
/// `422 UPGRADE_FAILED`: the app log's `__upgrade` entry at `index` ended `status`, with the
/// app log's `error`.
pub(super) fn upgrade_failed(why: &str, index: u64, status: &Status, error: &Value) -> ApiError {
    ApiError::new(422, "UPGRADE_FAILED", why)
        .with_details(json!({ "index": index, "status": status, "error": error }))
}

/// How long an upgrade that finds its bundle on the app's group already waits for the record of
/// the one that switched it, through another node: longer than that one may still be writing it.
const RECORD_WAIT: Duration =
    crate::node::SYSTEM_WRITE_TIMEOUT.saturating_add(Duration::from_secs(5));
const RECORD_PAUSE: std::time::Duration = std::time::Duration::from_millis(200);

/// Whether the record of `app` names all an upgrade would write already. A release that shares the
/// code is another one.
fn names(
    app: &crate::types::AppRecord,
    bundle: &str,
    compute_bundle: Option<&str>,
    release: Option<&PackageRef>,
) -> bool {
    app.bundle == bundle
        && app.compute_bundle.as_deref() == compute_bundle
        && app.release.as_ref() == release
}

/// Whether the record of `app_id` satisfies `named` within [`RECORD_WAIT`].
async fn is_recorded(
    node: &Node,
    app_id: &str,
    named: impl Fn(&crate::types::AppRecord) -> bool,
) -> bool {
    let recorded = || async {
        let app = node.app_now(app_id, &[]).await.map_err(drop)?.0;
        named(&app).then_some(()).ok_or(())
    };
    let wait = RECORD_WAIT;
    #[cfg(feature = "testing")]
    let wait = (crate::testing::RECORD_WAIT.get(&node.config.data_dir)).unwrap_or(wait);
    let within = crate::node::retry_within(wait, RECORD_PAUSE, recorded);
    within.await.is_ok()
}

/// `503 RESTORE_POINT_NOT_TAKEN`: the upgrade could not be undone, which whoever starts it
/// accepts with `withoutRestorePoint` or does not.
fn no_restore_point_taken(why: &ApiError) -> ApiError {
    ApiError::new(
        503,
        "RESTORE_POINT_NOT_TAKEN",
        &format!(
            "no restore point could be taken, so this upgrade could not be undone, and it did not \
             run: {}. A large app may need another try, as its snapshot goes on being built; send \
             withoutRestorePoint to upgrade without a way back",
            why.message
        ),
    )
}

/// It runs to its end in a task of its own, one per app on this node: a caller that goes away
/// while the restore point is waited for never leaves the app on code its record does not name.
async fn run_upgrade(
    node: &Node,
    app_id: String,
    target: Target,
    migrate: Option<String>,
    who: Upgrader,
) -> ApiResult {
    let stopping = || ApiError::unavailable("the node is shutting down");
    let me = node.shared().ok_or_else(stopping)?;
    let Some(upgrading) = me.begin_upgrade(&app_id) else {
        return Err(ApiError::new(
            409,
            "UPGRADE_IN_PROGRESS",
            "an upgrade of this app runs already: once the app names the new release it is done; \
             sent again after that one ended, an upgrade that did not go through answers why",
        ));
    };
    let (done, ended) = tokio::sync::oneshot::channel();
    node.spawn_until_stopped(async move {
        let answer = upgrade_guarded(&me, app_id, target, migrate, who).await;
        drop(upgrading);
        let _gone = done.send(answer);
    });
    ended.await.unwrap_or_else(|_| Err(stopping()))
}

/// The body of [`run_upgrade`].
async fn upgrade_guarded(
    node: &Node,
    app_id: String,
    target: Target,
    migrate: Option<String>,
    who: Upgrader,
) -> ApiResult {
    let Target {
        bundle,
        compute_bundle,
        release,
        class,
    } = target;
    // Judged once, before the migration runs; `UpgradeApp` carries this time
    // so `apply` judges the deadline at the same moment and never refuses
    // the record of an upgrade the app's group already ran.
    let begun = super::command_time(node);
    let has_compute = compute_bundle.is_some();
    let class = match class {
        Some(class) => class,
        None => run_class(node, &app_id, release.as_ref(), who.run.as_deref()).await,
    };
    #[cfg(feature = "testing")]
    crate::testing::upgrade_held(&node.config.data_dir).await;
    // Who may, and where to: judged here, for every path (one app, an
    // organization's run, a publisher's run), before anything runs on the
    // app's group; `UpgradeApp` judges both again.
    let judge_upgrade = |s: &crate::system::SystemState,
                         a: &crate::types::AppRecord|
     -> Option<ApiError> {
        if who.auto {
            if let Err(why) = s.auto_update_allows(a, release.as_ref(), class.as_ref(), begun) {
                return Some(crate::node::rejected(why));
            }
        }
        let to = s.governing(release.as_ref(), &bundle, begun);
        if !who.by_operator && !s.upgrade_keeps_authority(s.governing_release(a), to) {
            return Some(ApiError::forbidden(
                "an app whose owner upgrades it is not moved to a release its publisher upgrades",
            ));
        }
        if let Err(why) = s.within_deployment(a, release.as_ref(), who.run.as_deref()) {
            return Some(crate::node::rejected(why));
        }
        // The real gate: the app's group runs `__upgrade` before `UpgradeApp` is logged.
        let by_person = !who.auto
            && !who.by_operator
            && who.run.is_none()
            && crate::proof::key_proof_id(&who.consent).is_none();
        if let Err(why) = s.lineage_after(a, release.as_ref(), by_person, class.as_ref()) {
            return Some(crate::node::rejected(why));
        }
        if !who.by_operator
            && !s.upgrades_outside_offers(a, &who.actor, release.as_ref(), &bundle, begun)
        {
            return Some(crate::node::not_a_deployer());
        }
        if s.components_of(release.as_ref()) != a.components {
            return Some(ApiError::new(
                409,
                "COMPONENTS_CHANGED",
                "an app keeps the components it was made with: its package cannot gain or lose its app component in an upgrade",
            ));
        }
        if !who.by_operator {
            if let Err(why) = s.run_update_gate(
                a,
                release.as_ref(),
                class.as_ref(),
                who.run.as_deref(),
                &who.actor,
                begun,
            ) {
                return Some(crate::node::rejected(why));
            }
        }
        s.stalled_for_release(to, &a.org, begun)
            .map(|stall| crate::node::stalled(&stall))
    };
    let settled = |a: &crate::types::AppRecord| {
        migrate.is_none() && names(a, &bundle, compute_bundle.as_deref(), release.as_ref())
    };
    // On the app as its organization's own group has it, which root's mirror follows by moments.
    // Every replica's node must run the runtime the target needs, or the replicas below it could
    // not run the app once it moved.
    let judged = || async {
        let app = approved(node, &app_id, &who, &mut None).await?;
        if app.restore.is_some() {
            return Err(crate::node::restore::app_restoring());
        }
        // Judged when it was recorded, which spent its second approval.
        if settled(&app) {
            return Ok(app);
        }
        if let Some(e) = node.sys(|s| judge_upgrade(s, &app)) {
            return Err(e);
        }
        if (who.run.as_deref()).is_some_and(|run| !node.sys(|s| knows_run(s, &app.org, run))) {
            return Err(ApiError::new(
                409,
                "NOT_IN_RUN",
                "the app is in an organization that does not know this run, so the run cannot move it",
            ));
        }
        // Taking the restore point took a while: an undo since is not to be upgraded over.
        if undone_since(node, &app, &who) {
            let why = crate::system::RUN_UNDONE;
            return Err(ApiError::new(409, "NOT_IN_RUN", why));
        }
        let label = release_label(release.as_ref(), &bundle);
        node.require_runtime(&app.replicas, release.as_ref(), &bundle, &label)
            .await?;
        let to = (bundle.as_str(), compute_bundle.as_deref());
        match held_back(node, &app, to, &who).await {
            Some(e) => Err(e),
            None => Ok(app),
        }
    };
    let refused = |e: ApiError| async {
        // Behind, this node says nothing of the release, nor of an app its run upgraded already.
        // An update on its own refused before anything ran is not the release's failure either: the leader tries it again after a
        // backoff (`node::auto_updates`), and a failed record would stop it applying until a
        // person upgraded the app.
        if who.auto || noted_nowhere(&e) {
            return Err(e);
        }
        let to = (bundle.as_str(), release.as_ref());
        Err(note_failed_upgrade(node, &app_id, to, &who, failure(&e), e).await)
    };
    let app = match boxed(&judged).await {
        Ok(app) => app,
        Err(e) => return refused(e).await,
    };
    // The bundle judged is the one the group must still run when it switches (`BundleMoved`).
    let judged_on = json!({ "bundle": app.bundle, "computeBundle": app.compute_bundle });
    // A compute-only app has no group state to switch: the directory record is all there is.
    let compute_only = node.sys(|s| !s.components_of(release.as_ref()).is_app());
    if compute_only && migrate.is_some() {
        return Err(ApiError::no_app_component());
    }
    // The restore point an undo goes back to, taken just before anything runs.
    let wait = who.restore_point_wait;
    let to = (bundle.as_str(), compute_bundle.as_deref());
    let taken = take_restore_point(node, &app, to, compute_only, wait).await;
    let restore_point = match taken {
        Ok(taken) => taken,
        // A replica that is down or has no snapshot yet is a passing failure: the leader tries an
        // update on its own again, a run its app, a person theirs.
        Err(e) if !who.without_restore_point => return Err(no_restore_point_taken(&e)),
        Err(e) => {
            warn!(app = %app_id, status = e.status, code = %e.code, "no restore point was taken; this upgrade cannot be undone");
            None
        }
    };
    // That took a while: who may, what is offered and the app's group may be others by now.
    let app = match boxed(&judged).await {
        Ok(app) => app,
        Err(e) => return refused(e).await,
    };
    // Recorded meanwhile, it writes no record here: its group must run that code already, or it
    // would switch with no restore point recorded.
    let judged_on = if settled(&app) {
        json!({ "bundle": app.bundle, "computeBundle": app.compute_bundle })
    } else {
        judged_on
    };
    let taken_of = (restore_point.as_ref()).and_then(|p| p.file.as_ref().map(|f| f.group));
    if taken_of.is_some_and(|group| group != app.group) {
        return Err(ApiError::unavailable(MOVED_MEANWHILE));
    }
    let ran = if compute_only {
        Ok(crate::app::Applied {
            index: 0,
            status: Status::Ok,
            result: Value::Null,
            error: Value::Null,
            events: Vec::new(),
            conflict: false,
        })
    } else {
        node.call(&CallRequest::host(
            app_id.clone(),
            "__upgrade",
            json!({
                "bundle": bundle, "computeBundle": compute_bundle, "migrate": migrate, "from": judged_on,
                "group": app.group, "restorePoint": restore_point.as_ref().and_then(|p| p.file.as_ref()),
            }),
            who.caller.clone(),
        ))
        .await
    };
    #[cfg(feature = "testing")]
    let ran = match ran {
        Ok(_) if node.loses_switch_answer() => Err(ApiError::unavailable("the answer was lost")),
        ran => ran,
    };
    let applied = match ran {
        Ok(a) => a,
        Err(e) => {
            // The app's group did not answer (no leader, a leader that is behind): passing, so
            // tried again rather than noted, as any failure of an update on its own is.
            if !who.auto && e.status != BEHIND {
                let to = (bundle.as_str(), release.as_ref());
                return Err(note_failed_upgrade(node, &app_id, to, &who, failure(&e), e).await);
            }
            return Err(e);
        }
    };
    // A refused or failed upgrade leaves the app on its bundle; say so as an
    // error, not a 200 a client can mistake for success. This one is the release's
    // own (the group ran it, or refused it for good), so it is noted for an update on
    // its own too, which then never applies that release again by itself.
    if applied.status != Status::Ok {
        let why = applied.error.as_str().map_or_else(
            || "the upgrade did not run".to_owned(),
            |e| format!("the upgrade did not run: {e}"),
        );
        let e = upgrade_failed(&why, applied.index, &applied.status, &applied.error);
        let to = (bundle.as_str(), release.as_ref());
        return Err(note_failed_upgrade(node, &app_id, to, &who, applied.error, e).await);
    }
    // The app now runs the new bundle: the directory says so too.
    let caught_up = applied.result["caughtUp"] == json!(true);
    let answer = UpgradeApplied {
        index: applied.index,
        status: applied.status,
        error: applied.error,
        compute: has_compute,
    };
    // Recorded already (sent again after its answer was lost), or by the upgrade that switched it
    // through another node: this one's record would drop that one's restore point.
    if settled(&app) || caught_up && is_recorded(node, &app_id, settled).await {
        return Ok(Json(json!(answer)));
    }
    // Catching up ran nothing, and the snapshot just taken is of the new code already.
    let restore_point = if caught_up {
        // Another upgrade may have recorded this code meanwhile, as a release that shares it.
        let now = node.app_now(&app_id, &[]).await?.0;
        if now.group != app.group {
            return Err(ApiError::unavailable(MOVED_MEANWHILE));
        }
        let point = if now.bundle == bundle && now.compute_bundle == compute_bundle {
            Some(crate::types::TakenRestorePoint::default())
        } else {
            let auto = who.auto.then_some(begun);
            switched_with(node, &now, &applied.result["switched"], auto).await?
        };
        if who.auto && point.is_none() {
            let e = no_undo_left(&now, release.as_ref(), &bundle);
            let error = json!({ "code": e.code, "message": e.message, "group": app.group });
            let to = (bundle.as_str(), release.as_ref());
            return Err(note_failed_upgrade(node, &app_id, to, &who, error, e).await);
        }
        point
    } else {
        restore_point
    };
    #[cfg(feature = "testing")]
    crate::testing::upgrade_record_held(&node.config.data_dir).await;
    let cmd = SystemCmd::UpgradeApp {
        app_id: app_id.clone(),
        bundle: bundle.clone(),
        compute_bundle,
        by_operator: who.by_operator,
        actor: who.actor.clone(),
        at: begun,
        run: who.run.clone(),
        consent: who.consent.clone(),
        release: release.clone(),
        class,
        auto: who.auto,
        restore_point,
        group: recorded_group(node, &app),
    };
    let written = boxed(|| write_upgrade(node, &cmd)).await;
    if let Err(e) = written {
        if who.run.is_none() || noted_nowhere(&e) {
            return Err(e);
        }
        let to = (bundle.as_str(), release.as_ref());
        return Err(note_failed_upgrade(node, &app_id, to, &who, failure(&e), e).await);
    }
    Ok(Json(json!(answer)))
}

/// Apply `to` to `app` unattended (`node::auto_updates`), judged by `auto_update_allows`, its
/// missing members created first; only a failure of the release itself is noted on the app.
/// `503 RESTORE_POINT_NOT_TAKEN` when its restore point takes longer than
/// [`crate::node::AUTO_RESTORE_POINT_WAIT`].
pub(crate) async fn auto_upgrade(
    node: &Node,
    app: &crate::types::AppRecord,
    to: &PackageRef,
) -> ApiResult {
    let service = to.service.clone().unwrap_or_default();
    let target = node
        .sys(|s| {
            let v = s
                .packages
                .records
                .get(&to.package)?
                .versions
                .get(&to.version)?;
            Some(Target {
                bundle: v.app_parts().get(&service).cloned()?,
                compute_bundle: v.compute.get(&service).cloned(),
                release: Some(to.clone()),
                class: None,
            })
        })
        .ok_or_else(|| crate::node::rejected(crate::system::AUTO_UPDATE_REFUSED))?;
    let mut target = target;
    let adds = adds_to(node, app, Some(to)).await?;
    if !adds.is_empty() {
        target.class = Some(move_class(node, &app.app_id, Some(to)).await);
        let _created = super::apps::judge_adds(node, app, to, &adds).await?;
        let node = node
            .shared()
            .ok_or_else(|| ApiError::unavailable("the node is shutting down"))?;
        let system = Principal {
            caller: Caller::System,
            session: None,
            api_key: None,
            issuer_release: None,
            consent_page: false,
            sys_index: None,
            joint_member: None,
        };
        super::apps::add_unit_members(&node, &system, app, to, &adds).await?;
    }
    run_upgrade(
        node,
        app.app_id.clone(),
        target,
        None,
        Upgrader {
            caller: Caller::System,
            actor: crate::system::AUTO_UPDATE.to_owned(),
            by_operator: false,
            consent: Value::Null,
            run: None,
            auto: true,
            from_release: node.sys(|s| s.auto_update_from(app)),
            restore_point_wait: crate::node::AUTO_RESTORE_POINT_WAIT,
            without_restore_point: false,
        },
    )
    .await
}

/// The restore point an upgrade of `app` to `bundle` and `compute` takes before it runs: none
/// needed (`file: None`) where nothing runs on the app's group (a compute-only app, the code it
/// runs already), else the group's snapshot on a replica (`Node::take_restore_point`).
async fn take_restore_point(
    node: &Node,
    app: &crate::types::AppRecord,
    (bundle, compute): (&str, Option<&str>),
    compute_only: bool,
    wait: std::time::Duration,
) -> Result<Option<crate::types::TakenRestorePoint>, ApiError> {
    if compute_only || app.bundle == bundle && app.compute_bundle.as_deref() == compute {
        return Ok(Some(crate::types::TakenRestorePoint::default()));
    }
    let file = node.take_restore_point(app, wait).await?;
    Ok(Some(crate::types::TakenRestorePoint { file: Some(file) }))
}

/// `switched` as a `component::Switched`: only one whose restore point is of `app`'s present group
/// and of the code its record names.
fn switch_of_record(
    app: &crate::types::AppRecord,
    switched: &Value,
) -> Option<crate::component::Switched> {
    let s = serde_json::from_value::<crate::component::Switched>(switched.clone()).ok()?;
    let left_recorded = s.bundle == app.bundle && s.compute_bundle == app.compute_bundle;
    (left_recorded && s.restore_point.group == app.group).then_some(s)
}

/// The restore point of [`switch_of_record`], unless its node lost it. Where that node cannot say, a
/// person's upgrade names it all the same, and an update on its own, begun at `auto`, waits for as
/// long as the node would keep it.
async fn switched_with(
    node: &Node,
    app: &crate::types::AppRecord,
    switched: &Value,
    auto: Option<u64>,
) -> Result<Option<crate::types::TakenRestorePoint>, ApiError> {
    let Some(switched) = switch_of_record(app, switched) else {
        return Ok(None);
    };
    let kept_until = switched.ts_ms / 1000 + crate::node::NAMED_POINT_FOR.as_secs();
    let file = switched.restore_point;
    match (node.has_restore_point(&app.app_id, &file).await, auto) {
        (Ok(false), _) => Ok(None),
        (Err(_), Some(now)) if now >= kept_until => Ok(None),
        (Err(e), Some(_)) => Err(e),
        _ => Ok(Some(crate::types::TakenRestorePoint { file: Some(file) })),
    }
}

/// `409 NO_UNDO_LEFT`: `app` runs `release` already, its record does not say so, and an update on
/// its own is never recorded without an undo.
fn no_undo_left(
    app: &crate::types::AppRecord,
    release: Option<&PackageRef>,
    bundle: &str,
) -> ApiError {
    let runs = release_label(release, bundle);
    let named = release_label(app.release.as_ref(), &app.bundle);
    let why = format!(
        "the app runs {runs}, its record names {named}, and no undo is left; an upgrade to {runs} \
         by hand repairs the record, for an instance of a deployment only while that offers {runs}"
    );
    ApiError::new(409, crate::system::NO_UNDO_LEFT, &why)
}

/// Refused `409 RELEASE_DEADLINE` when `app`, upgraded to `bundle` of
/// `release`, may start no new work at `now`
/// ([`crate::system::SystemState::stalled_for_release`]).
pub(crate) fn refuse_stalled(
    node: &Node,
    app: &crate::types::AppRecord,
    bundle: &str,
    release: Option<&PackageRef>,
    now: u64,
) -> Result<(), ApiError> {
    match node.sys(|s| {
        let to = s.governing(release, bundle, now);
        s.stalled_for_release(to, &app.org, now)
    }) {
        Some(stall) => Err(crate::node::stalled(&stall)),
        None => Ok(()),
    }
}

/// The group an upgrade of `app` names in its record, once every node reads one there.
fn recorded_group(node: &Node, app: &crate::types::AppRecord) -> Option<u64> {
    let named = node.feature_logged(crate::system::cluster_version::Feature::WholeUndos);
    named.then_some(app.group)
}

/// Write the `UpgradeApp` `cmd`. One sent again after its answer was lost is refused though the run
/// upgraded the app, so a run's refusal is told apart first: [`run_upgraded`], or `503` when the
/// app's group cannot say.
async fn write_upgrade(node: &Node, cmd: &SystemCmd) -> Result<Value, ApiError> {
    #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
    let mut out = boxed(|| node.sys_write(cmd)).await;
    #[cfg(feature = "testing")]
    if out.is_ok() {
        if node.loses_upgrade_answer() {
            return Err(ApiError::unavailable("the answer was lost"));
        }
        if node.sends_upgrade_twice() {
            out = boxed(|| node.sys_write(cmd)).await;
        }
    }
    let SystemCmd::UpgradeApp {
        app_id,
        run: Some(run),
        ..
    } = cmd
    else {
        return out;
    };
    if out.as_ref().is_err_and(|e| e.status != BEHIND) {
        let now = || async { node.app_now_asking(app_id, &[], Some(run), &mut None).await };
        if let Some(e) = boxed(now).await.err().filter(noted_nowhere) {
            return Err(e);
        }
    }
    out
}

/// The future `make` makes, on the heap and never in its caller's frame: an upgrade approved on the
/// consent page nests nearly a worker's whole stack in a debug build.
fn boxed<F: Future>(make: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(make())
}

/// Whether `e` is no failure of a run's app, whose record stays as it is: this node or a group is
/// behind, the run upgraded the app before, or an undo or a restore was at it, which that record
/// tells of.
fn noted_nowhere(e: &ApiError) -> bool {
    let overtaken = crate::system::UPGRADED_GROUP_GONE.code();
    e.status == BEHIND || [RUN_UPGRADED, APP_RESTORING, overtaken].contains(&e.code.as_str())
}

/// Whether a run comes back to the app `e` is of: a node or its group is behind, or a restore
/// fills it.
fn passing(e: &ApiError) -> bool {
    e.status == BEHIND || e.code == APP_RESTORING
}

/// Note on the app that its upgrade failed for `error`, and answer `e`, or [`run_upgraded`] when
/// the app's group says the run upgraded it before.
async fn note_failed_upgrade(
    node: &Node,
    app_id: &str,
    (bundle, release): (&str, Option<&PackageRef>),
    who: &Upgrader,
    error: Value,
    e: ApiError,
) -> ApiError {
    // An update on its own names the release it began from, so apply notes nothing if
    // another move of the app won meanwhile.
    let from_release = if who.auto {
        who.from_release.clone()
    } else {
        None
    };
    let noted = node
        .sys_write(&SystemCmd::UpgradeFailed {
            app_id: app_id.to_owned(),
            bundle: bundle.to_owned(),
            by: who.by(),
            at: command_time(node),
            error,
            run: who.run.clone(),
            release: release.cloned(),
            from_release,
        })
        .await;
    if who.run.is_some() && noted.is_ok_and(|v| v["stale"] == json!(true)) {
        run_upgraded()
    } else {
        e
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OrgUpgradeBody {
    package: String,
    version: String,
    /// Only the apps of this team (and, with `cascade`, of the teams below it).
    #[serde(default)]
    team: Option<String>,
    #[serde(default)]
    cascade: bool,
    #[serde(default)]
    migrate: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
    /// The operator's signature, for an operator's run.
    #[serde(default, rename = "operatorProof")]
    operator_proof: Option<OperatorProofBody>,
    /// As [`UpgradeBody::without_restore_point`], for each app.
    #[serde(default)]
    without_restore_point: bool,
}

/// The apps an organization-wide upgrade of `package` covers, as `apply`
/// derives them (`SystemState::org_run_apps`).
fn run_targets(
    node: &Node,
    org: &str,
    package: &str,
    team: Option<&str>,
    cascade: bool,
) -> Vec<crate::types::AppRecord> {
    node.sys(|s| {
        s.org_run_apps(org, package, team, cascade)
            .iter()
            .filter_map(|a| s.apps.records.get(a).cloned())
            .collect()
    })
}

/// Where `version` of the package moves an app (same service): its bundle, that
/// release's compute component and the release, if installed and the upgrader
/// may use it ([`upgrade_release`]).
fn target_bundle(
    node: &Node,
    app: &crate::types::AppRecord,
    version: &str,
    who: &Upgrader,
) -> Option<Target> {
    let r = node.release_of_app(app)?;
    let service = r.at.service.clone().unwrap_or_default();
    node.sys(|s| {
        let release = PackageRef {
            package: r.at.package.clone(),
            version: version.to_owned(),
            service: r.at.service.clone(),
            compute: false,
        };
        // An instance from a deployment runs what its developer chose, not what
        // its owner sees: a move that stays on the deployment (its offer that still
        // serves, or a unit member's own package) needs no visibility of the release, as
        // creating from the offer needs none; any other move does.
        let v = s
            .release_offered_to(app, &release, who.run.as_deref())
            .or_else(|| {
                upgrade_release(
                    s,
                    &release,
                    app,
                    &who.actor,
                    who.by_operator,
                    who.run.is_some(),
                )
            })?;
        let bundle = v.app_parts().get(&service).cloned()?;
        Some(Target {
            bundle,
            compute_bundle: v.compute.get(&service).cloned(),
            release: Some(release),
            class: None,
        })
    })
}

/// The release `to` an upgrade may move `app` to: one the upgrading account may use, or,
/// for the operator, one it installed or one the app's owner may use. A run moves an app
/// only to one its owner may use, whoever starts it. A release of another organization
/// never reaches an app.
fn upgrade_release<'s>(
    s: &'s SystemState,
    to: &PackageRef,
    app: &crate::types::AppRecord,
    actor: &str,
    by_operator: bool,
    in_run: bool,
) -> Option<&'s crate::system::PackageVersion> {
    let used = |by: &str| s.release_used(&to.package, &to.version, by);
    if by_operator {
        used(crate::system::OPERATOR).or_else(|| used(&app.owner))
    } else if in_run {
        used(&app.owner)
    } else {
        used(actor)
    }
}

/// Start an organization-wide upgrade: recorded, then run app by app in the
/// background; `GET /orgs/{org}/upgrades/{run}` follows it (the operator's: `GET /ops/orgs/{org}/upgrades/{run}`).
async fn start_run(
    node: Arc<Node>,
    org: String,
    body: OrgUpgradeBody,
    apps: Vec<crate::types::AppRecord>,
    who: Upgrader,
) -> ApiResult {
    start_run_with(
        node,
        org,
        body,
        apps,
        who,
        (BTreeMap::new(), BTreeMap::new()),
    )
    .await
}

/// [`start_run`], with a unit's member targets (`UpgradeRun::targets`).
async fn start_run_with(
    node: Arc<Node>,
    org: String,
    body: OrgUpgradeBody,
    apps: Vec<crate::types::AppRecord>,
    who: Upgrader,
    (targets, classes): (BTreeMap<String, crate::types::RunTarget>, Classes),
) -> ApiResult {
    let run_id = typed_id::<12>();
    let run = crate::types::UpgradeRun {
        run_id: run_id.clone(),
        package: body.package.clone(),
        version: body.version.clone(),
        team: body.team.clone(),
        cascade: body.cascade,
        by: who.by(),
        started_at: now_secs(),
        apps: apps.iter().map(|a| a.app_id.clone()).collect(),
        done: Vec::new(),
        failed: std::collections::BTreeMap::new(),
        finished: false,
        targets,
    };
    // A publisher's run spans organizations its own tenant does not hold: the
    // apps root's mirror finds go with the entry.
    let published = Some(node.sys(|s| s.upgrade_run_apps(&org, &run, &who.consent)));
    let stored = node
        .sys_write(&SystemCmd::StartUpgradeRun {
            org: org.clone(),
            run: Box::new(run.clone()),
            consent: who.consent.clone(),
            published,
        })
        .await?;
    // The run as it applied: its apps are the state's (`SystemState::upgrade_run_apps`).
    let run: crate::types::UpgradeRun = serde_json::from_value(stored).unwrap_or(run);
    let apps: Vec<crate::types::AppRecord> = apps
        .into_iter()
        .filter(|a| run.apps.contains(&a.app_id))
        .collect();
    let who = Upgrader {
        run: Some(run_id.clone()),
        ..who
    };
    let migrate = body.migrate.clone();
    let targets = run.targets.clone();
    let _task = tokio::spawn(async move {
        let note = |app_id: String, error: Option<Value>| {
            let cmd = SystemCmd::NoteRunOutcome {
                org: org.clone(),
                run_id: run_id.clone(),
                app_id,
                error,
            };
            let node = &node;
            async move { node.sys_write(&cmd).await }
        };
        let noted = |app: &String| {
            let noted = |s: &crate::system::SystemState| {
                let run = s.orgs.records.get(&org)?.upgrade_runs.get(&run_id)?;
                Some(run.done.contains(app) || run.failed.contains_key(app))
            };
            node.sys_org(&org, noted).unwrap_or(false)
        };
        // Counted from the end of the first pass, however long that took.
        let mut began: Option<std::time::Instant> = None;
        let mut left = apps;
        for tries in 0.. {
            // Settled before the pass: an app it leaves for later is always tried again.
            let spent = began.map_or(Duration::ZERO, |b| b.elapsed());
            let again = run_retry_after(tries, spent, node.run_retry_for(RUN_RETRY_FOR));
            let mut behind = Vec::new();
            // The organizations that did not answer in this pass: not asked again for their
            // other apps.
            let mut silent = BTreeMap::new();
            for app in left {
                // A unit moves whole: the rest is judged on what its earlier apps did.
                if !targets.is_empty() && !behind.is_empty() {
                    behind.push(app);
                    continue;
                }
                let app_id = app.app_id.clone();
                let home = node.app_here(&app_id).map_or(app.org.clone(), |a| a.org);
                let mut asked = Some(home.clone());
                let now = match silent.get(&home) {
                    Some(e) => Err(ApiError::clone(e)),
                    None => approved(&node, &app_id, &who, &mut asked).await,
                };
                // An app of another organization (a publisher's run, or one that moved) notes its
                // outcome on its own tenant's copy of the run: the run's tenant learns it here.
                let elsewhere = now.as_ref().map_or(&home, |a| &a.org) != &org;
                let behind_now = now.as_ref().err().filter(|e| e.status == BEHIND);
                if let (Some(e), Some(org)) = (behind_now, asked) {
                    let _known = silent.insert(org, e.clone());
                }
                let class = classes.get(&app_id).cloned();
                let at = (&targets, class);
                let app_now = (app_id.as_str(), now);
                let ran = run_one(&node, &org, &run_id, app_now, &body, &who, &migrate, at).await;
                let ran = ran.or_else(|e| (e.code == RUN_UPGRADED).then_some(()).ok_or(e));
                match (ran, again) {
                    (Err(e), Some(_)) if passing(&e) => behind.push(app),
                    // It did not pass: failed in this run, and no mark against the release.
                    (Err(e), None) if passing(&e) => {
                        let _noted = note(app_id, Some(failure(&e))).await;
                    }
                    // Or it ended before anything was written on the app.
                    (ran, _) if elsewhere || !noted(&app_id) => {
                        let _noted = note(app_id, ran.err().map(|e| failure(&e))).await;
                    }
                    _ => {}
                }
            }
            left = behind;
            let _since = began.get_or_insert_with(std::time::Instant::now);
            match again {
                Some(wait) if !left.is_empty() => tokio::time::sleep(wait).await,
                _ => break,
            }
            #[cfg(feature = "testing")]
            node.runs_let_go().await;
        }
        let _r = node
            .sys_write(&SystemCmd::FinishUpgradeRun { org, run_id })
            .await;
    });
    let page = run_page(run, None, MAX_REPORT_PAGE);
    Ok(Json(serde_json::to_value(page).unwrap_or_default()))
}

/// A run as the API answers it (`#UpgradeRun`): its terms and a page of its apps, by app id.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpgradeRunPage {
    run_id: String,
    package: String,
    version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team: Option<String>,
    cascade: bool,
    by: String,
    started_at: u64,
    finished: bool,
    items: Vec<RunApp>,
    next: Option<String>,
}

/// One app of a run: waiting, upgraded, or failed with why; in a unit's run, the release of its
/// own it moves to.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RunApp {
    app: String,
    status: RunAppStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<crate::types::RunTarget>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum RunAppStatus {
    Pending,
    Done,
    Failed,
}

fn run_page(run: crate::types::UpgradeRun, after: Option<&str>, limit: usize) -> UpgradeRunPage {
    let mut apps = run.apps.clone();
    apps.sort();
    let (apps, next) = report::page_of(apps, after, limit, Clone::clone);
    let items = apps
        .into_iter()
        .map(|app| {
            let (status, error) = match run.failed.get(&app) {
                Some(e) => (RunAppStatus::Failed, Some(e.clone())),
                None if run.done.contains(&app) => (RunAppStatus::Done, None),
                None => (RunAppStatus::Pending, None),
            };
            let target = run.targets.get(&app).cloned();
            RunApp {
                app,
                status,
                error,
                target,
            }
        })
        .collect();
    UpgradeRunPage {
        run_id: run.run_id,
        package: run.package,
        version: run.version,
        team: run.team,
        cascade: run.cascade,
        by: run.by,
        started_at: run.started_at,
        finished: run.finished,
        items,
        next,
    }
}

/// App `app_id`'s record, once `who` may upgrade it as its organization's own group has it now
/// (asked of that group's leader where this node holds no copy): a route's round is as old as
/// its step-up, a run's as old as the apps before this one. `asked` as [`Node::app_now_asking`]
/// leaves it.
async fn approved(
    node: &Node,
    app_id: &str,
    who: &Upgrader,
    asked: &mut Option<crate::types::OrgId>,
) -> Result<crate::types::AppRecord, ApiError> {
    let now = node
        .app_now_asking(app_id, &[&who.actor], who.run.as_deref(), asked)
        .await;
    let (app, standing) = now?;
    let approves = who.auto
        || who.by_operator
        || node.sys(|s| s.approves_upgrades_at(standing.as_deref(), &who.actor));
    if approves {
        Ok(app)
    } else {
        Err(ApiError::forbidden(crate::system::NOT_AN_UPGRADE_APPROVER))
    }
}

/// Whether run `run` moved `app` already.
fn moved_by(app: &crate::types::AppRecord, run: &str) -> bool {
    let last = app.last_upgrade.as_ref();
    last.is_some_and(|u| u.ok && u.run.as_deref() == Some(run))
}

/// The organization that keeps run `run`.
fn kept_by(s: &SystemState, run: &str) -> Option<crate::types::OrgId> {
    let mut orgs = s.orgs.records.iter();
    let org = orgs.find(|(_, o)| o.upgrade_runs.contains_key(run));
    org.map(|(id, _)| id.clone())
}

/// Whether the group of `org` finds run `run` when it judges the record of an app the run moved:
/// its own, or one of an organization it holds a copy of. `true` where root names no such run.
fn knows_run(s: &SystemState, org: &str, run: &str) -> bool {
    kept_by(s, run)
        .is_none_or(|by| by == org || crate::system::tenant_sync::named_orgs(s).contains(&by))
}

/// Whether an undo took `app` back since `who`'s run began, as the run's organization has it.
fn undone_since(node: &Node, app: &crate::types::AppRecord, who: &Upgrader) -> bool {
    let run = who.run.as_deref();
    let org = run.and_then(|run| node.sys(|s| kept_by(s, run)));
    org.is_some_and(|org| {
        let undone = |s: &SystemState| s.undone_since(run, app).then_some(());
        node.sys_org(&org, undone).is_some()
    })
}

/// Why `who`'s run may not move `app`, a unit's member, to the code `to` now: its instance, in
/// whichever organization it is, does not run the release the run moves the unit to. Never where
/// `app`'s group runs `to` already: its record then follows.
async fn held_back(
    node: &Node,
    app: &crate::types::AppRecord,
    (bundle, compute): (&str, Option<&str>),
    who: &Upgrader,
) -> Option<ApiError> {
    let run = who.run.as_deref()?;
    let Some(org) = node.sys(|s| kept_by(s, run)) else {
        return Some(instance_unknown());
    };
    // What the run noted first: the instance may move between the two reads.
    let (unit, noted) = node.sys_org(&org, |s| {
        let unit = s.unit_of_member(Some(run), &app.app_id)?;
        let r = s.orgs.records.get(&org)?.upgrade_runs.get(run)?;
        let noted = r.done.contains(&unit.instance) || r.failed.contains_key(&unit.instance);
        Some((unit, noted))
    })?;
    let instance = node.app_here(&unit.instance);
    let runs = instance.and_then(|a| node.release_of_app(&a));
    let why = instance_not_moved(&unit, runs.as_ref().map(|r| &r.at), noted)?;
    if app.bundle == bundle && app.compute_bundle.as_deref() == compute {
        return Some(why);
    }
    // Asked to go from `to` to `to`, the group switches nothing and says whether it is there.
    let code = json!({ "bundle": bundle, "computeBundle": compute });
    let mut args = code.clone();
    args["from"] = code;
    let there = CallRequest::host(app.app_id.clone(), "__upgrade", args, who.caller.clone());
    match node.call(&there).await {
        Ok(ran) if ran.status == Status::Ok => None,
        Err(e) if e.status == BEHIND => Some(e),
        _ => Some(why),
    }
}

fn instance_unknown() -> ApiError {
    ApiError::unavailable(
        "this node does not know yet whether the unit's instance moved; try again",
    )
}

/// Why a member of `unit` waits or stays, with its instance on `runs`: not known yet until the run
/// `noted` how the instance's move ended.
fn instance_not_moved(
    unit: &crate::types::UnitMove,
    runs: Option<&PackageRef>,
    noted: bool,
) -> Option<ApiError> {
    if runs.is_some_and(|r| (&r.package, &r.version) == (&unit.package, &unit.version)) {
        return None;
    }
    Some(if noted {
        ApiError::new(
            409,
            "INSTANCE_NOT_MOVED",
            "the unit's instance does not run the release this run moves it to, so this member stays",
        )
    } else {
        instance_unknown()
    })
}

/// How long a run waits after a pass, `tries` before it, to go over the apps it found behind
/// again: half a second, doubling to 30 s; `None` for a pass begun `limit` in.
fn run_retry_after(tries: u32, elapsed: Duration, limit: Duration) -> Option<Duration> {
    let wait = Duration::from_millis(500 << tries.min(6)).min(MAX_RUN_WAIT);
    (elapsed < limit).then_some(wait)
}

/// `e` as an app's upgrade records it.
fn failure(e: &ApiError) -> Value {
    json!({ "code": e.code, "message": e.message })
}

/// One app of a run, as [`approved`] answered for it, judged and upgraded as the run's loop does
/// ([`start_run_with`]). Every failure but `503` (behind: tried again) is noted on the app;
/// [`run_upgraded`] is none.
#[allow(
    clippy::too_many_arguments,
    reason = "the run's loop state, handed to one app's step"
)]
async fn run_one(
    node: &Node,
    org: &str,
    run_id: &str,
    (app_id, now): (&str, Result<crate::types::AppRecord, ApiError>),
    body: &OrgUpgradeBody,
    who: &Upgrader,
    migrate: &Option<String>,
    (targets, class): (
        &BTreeMap<String, crate::types::RunTarget>,
        Option<Option<crate::types::UpgradeClass>>,
    ),
) -> Result<(), ApiError> {
    let noted = |bundle: String, release: Option<PackageRef>, e: ApiError| async move {
        let to = (bundle.as_str(), release.as_ref());
        Err(note_failed_upgrade(node, app_id, to, who, failure(&e), e).await)
    };
    // An earlier pass moved it, though its answer was lost; somebody may have moved it on since.
    // The group it was moved in says so of the run, which a publisher's organization keeps.
    let done = |at: &str| {
        let run = |s: &crate::system::SystemState| {
            let run = s.orgs.records.get(org)?.upgrade_runs.get(run_id)?;
            Some(run.done.iter().any(|a| a == app_id))
        };
        node.sys_org(at, run).unwrap_or(false)
    };
    let seen = now.as_ref().ok().cloned();
    let seen = seen.or_else(|| node.app_here(app_id));
    if done(org) || seen.is_some_and(|app| moved_by(&app, run_id) || done(&app.org)) {
        return Ok(());
    }
    // As it is now, not as it was when the run began: it may have moved or changed hands since.
    let app = match now {
        Ok(app) => app,
        Err(e) if noted_nowhere(&e) => return Err(e),
        Err(e) => return noted(String::new(), None, e).await,
    };
    // Judged as `UpgradeApp { run }` judges it, before anything runs
    // on the app's group: an app on another package or a newer
    // release is noted as failed.
    let refused = node.sys_with_org(org, |s, o| {
        o?; // membership gate on the tenant
        let r = s.orgs.records.get(org)?.upgrade_runs.get(run_id)?;
        s.run_may_move(r, &app).err()
    });
    if let Some(why) = refused {
        let e = ApiError::new(409, "NOT_IN_RUN", why);
        return noted(String::new(), None, e).await;
    }
    if app.restore.is_some() {
        return Err(crate::node::restore::app_restoring());
    }
    let version = targets
        .get(app_id)
        .map_or(body.version.as_str(), |t| t.version.as_str());
    let Some(t) = target_bundle(node, &app, version, who) else {
        let e = ApiError::new(
            409,
            "NOT_INSTALLED",
            "the release ships no bundle for this app's service",
        );
        return noted(String::new(), None, e).await;
    };
    // Only the deployment's managers move its instances: an app from a
    // deployment the run would take off its offer is noted as failed.
    let outside = node.sys(|s| s.within_deployment(&app, t.release.as_ref(), who.run.as_deref()));
    if outside.is_err() {
        let e = crate::node::outside_deployment();
        return noted(t.bundle, t.release, e).await;
    }
    let moves = |t: Target| run_upgrade(node, app_id.to_owned(), t, migrate.clone(), who.clone());
    if t.bundle != app.bundle || t.compute_bundle != app.compute_bundle {
        return moves(Target { class, ..t }).await.map(drop);
    }
    // Same code: nothing to run on the app's group, though its
    // release (a frontend-only one) may differ, which the
    // directory records; who may is judged as for any upgrade,
    // and a refusal is noted on the app and the run.
    let class = match class {
        Some(class) => class,
        None => run_class(node, app_id, t.release.as_ref(), who.run.as_deref()).await,
    };
    let written = match approved(node, app_id, who, &mut None).await {
        Err(e) => Err(e),
        // Other code since: its group has some to run after all.
        Ok(now) if now.bundle != t.bundle || now.compute_bundle != t.compute_bundle => {
            let class = Some(class);
            return moves(Target { class, ..t }).await.map(drop);
        }
        // Moved already: another record would drop its restore point.
        Ok(now)
            if names(
                &now,
                &t.bundle,
                t.compute_bundle.as_deref(),
                t.release.as_ref(),
            ) =>
        {
            return Ok(());
        }
        Ok(now) => {
            let to = (t.bundle.as_str(), t.compute_bundle.as_deref());
            if let Some(e) = held_back(node, &now, to, who).await {
                return if noted_nowhere(&e) {
                    Err(e)
                } else {
                    noted(t.bundle, t.release, e).await
                };
            }
            let cmd = SystemCmd::UpgradeApp {
                app_id: app_id.to_owned(),
                bundle: t.bundle.clone(),
                compute_bundle: t.compute_bundle,
                by_operator: who.by_operator,
                actor: who.actor.clone(),
                at: command_time(node),
                run: who.run.clone(),
                consent: who.consent.clone(),
                release: t.release.clone(),
                class,
                auto: false,
                restore_point: Some(crate::types::TakenRestorePoint::default()),
                group: recorded_group(node, &now),
            };
            write_upgrade(node, &cmd).await
        }
    };
    match written {
        Err(e) if !noted_nowhere(&e) => noted(t.bundle, t.release, e).await,
        written => written.map(drop),
    }
}

/// Upgrade every app of an organization (or a team, with `cascade` its
/// subtree) that runs `package` to `version`: for the organization's owner or an
/// admin, with one passkey assertion over the whole run, where owners hold app upgrades. Each app is still checked on its own
/// (`UpgradeApp`).
async fn org_upgrade(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(mut body): Json<OrgUpgradeBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    owner_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    run_refusal(&node, &org, &account)?;
    // Installed from the registry first if the cluster lacks the release.
    let _bundle = node
        .resolve_release(
            &body.package,
            Some(&body.version),
            None,
            (&account, Some(&org)),
            Via::Account,
        )
        .await;
    let consent = consent(
        &node,
        &p,
        &format!("org:{org}"),
        "__upgrade_org",
        &json!({
            "package": body.package, "version": body.version, "team": body.team,
            "cascade": body.cascade, "migrate": body.migrate,
        }),
        body.confirm.take(),
    )
    .await?;
    let apps = run_targets(
        &node,
        &org,
        &body.package,
        body.team.as_deref(),
        body.cascade,
    );
    let who = Upgrader {
        caller: Caller::Account {
            account: account.clone(),
        },
        actor: account,
        by_operator: false,
        consent,
        run: None,
        auto: false,
        from_release: None,
        restore_point_wait: crate::node::RESTORE_POINT_WAIT,
        without_restore_point: body.without_restore_point,
    };
    start_run(node, org, body, apps, who).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PublisherUpgradeBody {
    version: String,
    #[serde(default)]
    without_restore_point: bool,
    #[serde(default)]
    migrate: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Upgrade the instances of `package` the starter may upgrade, with one passkey
/// assertion over the run, kept on the publisher organization (`org`, which proved it
/// holds the package's key); each app is still checked on its own. For an owner or admin
/// of `org`, over the instances of the organizations they are an owner or admin of (their
/// own included), never another organization's.
async fn publisher_upgrade(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, package)): Path<(String, String)>,
    Json(mut body): Json<PublisherUpgradeBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    owner_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let publishes = node.sys_with_org(&org, |s, o| {
        o.is_some_and(|o| o.role(&account).is_some())
            && s.packages
                .records
                .get(&package)
                .and_then(|pk| s.publisher_for_package(&package, &pk.signer_id))
                .is_some_and(|owner| *owner == org)
    });
    if !publishes {
        return Err(ApiError::not_found(
            "the organization publishes no such package",
        ));
    }
    run_refusal(&node, &org, &account)?;
    // Installed from the registry first if the cluster lacks the release.
    let _bundle = node
        .resolve_release(
            &package,
            Some(&body.version),
            None,
            (&account, Some(&org)),
            Via::Account,
        )
        .await;
    let consent = consent(
        &node,
        &p,
        &format!("org:{org}"),
        "__upgrade_published",
        &json!({ "package": package, "version": body.version, "migrate": body.migrate }),
        body.confirm.take(),
    )
    .await?;
    let apps: Vec<crate::types::AppRecord> = node.sys(|s| {
        s.published_run_apps(&package, &account)
            .iter()
            .filter_map(|a| s.apps.records.get(a).cloned())
            .collect()
    });
    let who = Upgrader {
        caller: Caller::Account {
            account: account.clone(),
        },
        actor: account,
        by_operator: false,
        consent,
        run: None,
        auto: false,
        from_release: None,
        restore_point_wait: crate::node::RESTORE_POINT_WAIT,
        without_restore_point: body.without_restore_point,
    };
    let run = OrgUpgradeBody {
        package,
        version: body.version,
        team: None,
        cascade: false,
        migrate: body.migrate,
        confirm: None,
        operator_proof: None,
        without_restore_point: body.without_restore_point,
    };
    start_run(node, org, run, apps, who).await
}

/// [`org_upgrade`] by the operator, where the deployment gave it app upgrades.
async fn ops_org_upgrade(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(mut body): Json<OrgUpgradeBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    operator_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    if !node.sys(|s| s.orgs.records.contains_key(&org)) {
        return Err(ApiError::not_found("no such organization"));
    }
    let consent = operator_proof(
        &node,
        &format!("org:{org}"),
        "__upgrade_org",
        &json!({
            "package": body.package, "version": body.version, "team": body.team,
            "cascade": body.cascade, "migrate": body.migrate,
        }),
        body.operator_proof.take(),
    )?;
    let apps = run_targets(
        &node,
        &org,
        &body.package,
        body.team.as_deref(),
        body.cascade,
    );
    let who = Upgrader {
        caller: Caller::Public,
        actor: String::new(),
        by_operator: true,
        consent,
        run: None,
        auto: false,
        from_release: None,
        restore_point_wait: crate::node::RESTORE_POINT_WAIT,
        without_restore_point: body.without_restore_point,
    };
    start_run(node, org, body, apps, who).await
}

/// An organization-wide upgrade's progress, cascade included.
async fn org_upgrade_status(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, run)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    // Membership is read from the org's tenant group; the upgrade runs are
    // still written on root (the Updates area has not flipped), so they are
    // read from root — the org record is split by field across the two shards
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let r = node
        .sys_with_org(&org, |s, o| {
            o?.role(&account)?;
            s.orgs.records.get(&org)?.upgrade_runs.get(&run).cloned()
        })
        .ok_or_else(|| ApiError::not_found("no such upgrade"))?;
    let page = run_page(r, after.as_deref(), limit);
    Ok(Json(serde_json::to_value(page).unwrap_or_default()))
}

/// [`org_upgrade_status`] for the operator, who is no member: how it follows a run it started.
async fn ops_org_upgrade_status(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, run)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    operator(&node, &headers)?;
    let r = node
        .sys(|s| s.orgs.records.get(&org)?.upgrade_runs.get(&run).cloned())
        .ok_or_else(|| ApiError::not_found("no such upgrade"))?;
    let page = run_page(r, after.as_deref(), limit);
    Ok(Json(serde_json::to_value(page).unwrap_or_default()))
}

/// Run an organization-wide upgrade again for the apps that failed, under the
/// same terms, as a new run.
async fn org_upgrade_retry(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, run)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let prev = node
        .sys(|s| s.orgs.records.get(&org)?.upgrade_runs.get(&run).cloned())
        .ok_or_else(|| ApiError::not_found("no such upgrade"))?;
    let failed: Vec<crate::types::AppRecord> = node.sys(|s| {
        prev.failed
            .keys()
            .filter_map(|a| s.apps.records.get(a).cloned())
            .collect()
    });
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let mut retry = OrgUpgradeBody {
        package: prev.package.clone(),
        version: prev.version.clone(),
        team: prev.team.clone(),
        cascade: prev.cascade,
        migrate: None,
        confirm: serde_json::from_value(body["confirm"].clone()).ok(),
        operator_proof: None,
        without_restore_point: body["withoutRestorePoint"] == json!(true),
    };
    if prev.by == crate::system::OPERATOR {
        operator(&node, &headers)?;
        operator_holds(&node, |g| g.app_upgrades, "app upgrades")?;
        let consent = operator_proof(
            &node,
            &format!("org:{org}"),
            "__upgrade_org_retry",
            &json!({ "run": run }),
            serde_json::from_value(body["operatorProof"].clone()).ok(),
        )?;
        let who = Upgrader {
            caller: Caller::Public,
            actor: String::new(),
            by_operator: true,
            consent,
            run: None,
            auto: false,
            from_release: None,
            restore_point_wait: crate::node::RESTORE_POINT_WAIT,
            without_restore_point: retry.without_restore_point,
        };
        return start_run(node, org, retry, failed, who).await;
    }
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    owner_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    run_refusal(&node, &org, &account)?;
    let consent = consent(
        &node,
        &p,
        &format!("org:{org}"),
        "__upgrade_org_retry",
        &json!({ "run": run }),
        retry.confirm.take(),
    )
    .await?;
    let who = Upgrader {
        caller: Caller::Account {
            account: account.clone(),
        },
        actor: account,
        by_operator: false,
        consent,
        run: None,
        auto: false,
        from_release: None,
        restore_point_wait: crate::node::RESTORE_POINT_WAIT,
        without_restore_point: retry.without_restore_point,
    };
    start_run(node, org, retry, failed, who).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpsUpgradeBody {
    #[serde(default)]
    without_restore_point: bool,
    #[serde(default)]
    bundle: Option<String>,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    service: Option<String>,
    #[serde(default)]
    migrate: Option<String>,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// Upgrade any app, on a cluster whose operator manages upgrades. The release
/// must be installed already (`/ops/packages`).
async fn ops_upgrade(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<OpsUpgradeBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    operator_holds(&node, |g| g.app_upgrades, "app upgrades")?;
    // The release the operator installed a moment ago may have committed on
    // the system leader but not applied here yet: read fresh, or it is
    // answered `NOT_INSTALLED`.
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let app_id = node.canonical_app_id(&app_id);
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(&app_id, None).await?;
    let current = node.release_of_app(&app);
    let target = match (body.bundle, body.version) {
        (Some(b), _) => {
            let compute = node
                .sys(|s| s.compute_of(&b, crate::system::OPERATOR))
                .map_err(|why| ApiError::bad_request(AMBIGUOUS_COMPUTE, why))?;
            Target {
                bundle: b,
                compute_bundle: compute,
                release: None,
                class: None,
            }
        }
        (None, Some(version)) => {
            let package = body
                .package
                .or_else(|| current.as_ref().map(|r| r.at.package.clone()))
                .ok_or_else(|| {
                    ApiError::bad_request("BAD_REQUEST", "name the package to upgrade to")
                })?;
            let service = body
                .service
                .or_else(|| current.as_ref().and_then(|r| r.at.service.clone()))
                .unwrap_or_default();
            node.sys(|s| {
                let release = PackageRef {
                    package: package.clone(),
                    version: version.clone(),
                    service: (!service.is_empty()).then(|| service.clone()),
                    compute: false,
                };
                let v = upgrade_release(s, &release, &app, crate::system::OPERATOR, true, false)?;
                Some(Target {
                    bundle: v.app_parts().get(&service).cloned()?,
                    compute_bundle: v.compute.get(&service).cloned(),
                    release: Some(release),
                    class: None,
                })
            })
            .ok_or_else(|| {
                ApiError::new(
                    409,
                    "NOT_INSTALLED",
                    &format!("{package} {version} is not installed"),
                )
            })?
        }
        (None, None) => {
            return Err(ApiError::bad_request(
                "BAD_REQUEST",
                "name a version or a bundle",
            ))
        }
    };
    // A raw hash is the operator's own, or one the app's owner may name.
    if !node.sys(|s| {
        s.sees_bundle(&target.bundle, crate::system::OPERATOR)
            || s.sees_bundle(&target.bundle, &app.owner)
    }) {
        return Err(crate::node::rejected("unknown bundle"));
    }
    // Signed before the upgrade runs on the app's group.
    let consent = operator_proof(
        &node,
        &app_id,
        "__upgrade",
        &json!({ "bundle": target.bundle, "migrate": body.migrate }),
        body.operator_proof,
    )?;
    run_upgrade(
        &node,
        app_id,
        target,
        body.migrate,
        Upgrader {
            caller: Caller::Public,
            actor: String::new(),
            by_operator: true,
            consent,
            run: None,
            auto: false,
            from_release: None,
            restore_point_wait: crate::node::RESTORE_POINT_WAIT,
            without_restore_point: body.without_restore_point,
        },
    )
    .await
}

/// This area's routes, merged into [`super::router`].
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UnitUpgradeBody {
    version: String,
    #[serde(default)]
    without_restore_point: bool,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Upgrade an instance and the apps its release created with it (`AppRecord::links`) in
/// one consent: the instance to `version` of its package, and each member the target
/// release's `uses` gives a release other than the one it runs to that release (the one
/// its lock pinned, else the newest installed one inside its range). One passkey
/// assertion over the instance, its version and every member's target; then each app is
/// upgraded on its own, as an organization's run does (`UpgradeApp { run }`).
async fn app_upgrade_unit(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(mut body): Json<UnitUpgradeBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = holder(&node, &headers).await?;
    let version = body.version.clone();
    let without = body.without_restore_point;
    upgrade_unit(&node, &p, &app_id, &version, without, body.confirm.take()).await
}

/// What upgrading a unit to `version` moves (targets, member records) and the members it creates
/// first (`adds`): the one plan the route and the consent page judge on the current state.
pub(crate) struct UnitPlan {
    pub app: crate::types::AppRecord,
    pub target: PackageRef,
    pub targets: BTreeMap<String, crate::types::RunTarget>,
    pub members: Vec<crate::types::AppRecord>,
    pub adds: BTreeMap<String, (String, String)>,
}

/// [`UnitPlan`] for `app_id` to `version`, as `account` (who must be one who may upgrade
/// it); the release is installed from the registry first if the cluster lacks it.
pub(crate) async fn unit_plan(
    node: &Node,
    account: &str,
    app_id: &str,
    version: &str,
) -> Result<UnitPlan, ApiError> {
    owner_holds(node, |g| g.app_upgrades, "app upgrades")?;
    // As of a round of its organization's tenant group, the record read after it.
    let app = node.app_caught_up(app_id, None).await?;
    if let Some(e) = upgrade_refusal(node, &app, account) {
        return Err(e);
    }
    let current = node
        .release_of_app(&app)
        .ok_or_else(|| ApiError::bad_request("NOT_A_UNIT", "this app runs no package release"))?;
    let target = PackageRef {
        package: current.at.package.clone(),
        version: version.to_owned(),
        service: current.at.service.clone(),
        compute: false,
    };
    // Before anything of the target is read, or a passkey asked for: a unit from a
    // deployment moves only to its offer that still serves, as one app's upgrade does; any
    // other only to a release the account may use, else answered as a missing one.
    if app.deployment.is_some() {
        if node.sys(|s| s.release_offered_to(&app, &target, None).is_none()) {
            return Err(crate::node::outside_deployment());
        }
    } else {
        let _bundle = node
            .resolve_release(
                &target.package,
                Some(version),
                target.service.as_deref(),
                (account, Some(&app.org)),
                Via::Account,
            )
            .await?;
    }
    let unit =
        super::apps::unit_members(node, &target, &app.owner, app.deployment.as_deref()).await?;
    if app.links.is_empty() && unit.is_empty() {
        return Err(ApiError::bad_request(
            "NOT_A_UNIT",
            "this app has no apps of its own, nor would this release create any: upgrade it with /apps/{app}/upgrade",
        ));
    }
    let adds = adds_of(node, &app, &unit).await?;
    let mut targets = BTreeMap::new();
    let mut members = Vec::new();
    for (name, member_id) in &app.links {
        let Some((package, version)) = unit.members.get(name) else {
            continue;
        };
        let Some(member) = node.sys(|s| s.apps.records.get(member_id).cloned()) else {
            continue;
        };
        let runs = node.release_of_app(&member).map(|r| r.at);
        if runs
            .as_ref()
            .is_some_and(|r| &r.version == version && &r.package == package)
        {
            continue;
        }
        if runs.as_ref().is_some_and(|r| &r.package != package) {
            return Err(ApiError::conflict(&format!(
                "{name} runs another package than {package}: upgrade it on its own"
            )));
        }
        let _prev = targets.insert(
            member_id.clone(),
            crate::types::RunTarget {
                package: package.clone(),
                version: version.clone(),
            },
        );
        members.push(member);
    }
    Ok(UnitPlan {
        app,
        target,
        targets,
        members,
        adds,
    })
}

/// The members `unit` (a target release's) creates that `app` lacks, by name: package and
/// release. Refused `409 FEATURE_NOT_ACTIVE` while a node cannot apply a member joining.
async fn adds_of(
    node: &Node,
    app: &crate::types::AppRecord,
    unit: &super::apps::Unit,
) -> Result<BTreeMap<String, (String, String)>, ApiError> {
    let adds: BTreeMap<_, _> = unit
        .members
        .iter()
        .filter(|(name, _)| !app.links.contains_key(*name))
        .map(|(name, m)| (name.clone(), m.clone()))
        .collect();
    if !adds.is_empty() {
        node.require_features(&[crate::system::cluster_version::Feature::UnitJoin])
            .await?;
    }
    Ok(adds)
}

/// [`adds_of`] the release `to`, as an upgrade of `app` alone (the route's or an update on
/// its own) creates them first; none for a raw upload.
pub(crate) async fn adds_to(
    node: &Node,
    app: &crate::types::AppRecord,
    to: Option<&PackageRef>,
) -> Result<BTreeMap<String, (String, String)>, ApiError> {
    let Some(to) = to else {
        return Ok(BTreeMap::new());
    };
    let unit = super::apps::unit_members(node, to, &app.owner, app.deployment.as_deref()).await?;
    adds_of(node, app, &unit).await
}

/// Upgrade the unit of `app_id` to `version` as `p`, with `confirm` the step-up's answer:
/// the route's, and the consent page's for an `upgradeUnit` request.
pub(crate) async fn upgrade_unit(
    node: &Node,
    p: &Principal,
    app_id: &str,
    version: &str,
    without_restore_point: bool,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let account = p.account()?;
    let plan = unit_plan(node, &account, app_id, version).await?;
    let class = unit_gate(node, &plan, &account).await?;
    let _created = super::apps::judge_adds(node, &plan.app, &plan.target, &plan.adds).await?;
    let consent = consent(
        node,
        p,
        &format!("org:{}", plan.app.org),
        "__upgrade_unit",
        &unit_consent_args(&plan),
        confirm,
    )
    .await?;
    let node = node
        .shared()
        .ok_or_else(|| ApiError::unavailable("the node is shutting down"))?;
    // Members first, so the instance's new code never runs without the apps it links.
    super::apps::add_unit_members(&node, p, &plan.app, &plan.target, &plan.adds).await?;
    let who = Upgrader {
        caller: Caller::Account {
            account: account.clone(),
        },
        actor: account,
        by_operator: false,
        consent,
        run: None,
        auto: false,
        from_release: None,
        restore_point_wait: crate::node::RESTORE_POINT_WAIT,
        without_restore_point,
    };
    let run = OrgUpgradeBody {
        package: plan.target.package,
        version: plan.target.version,
        team: None,
        cascade: false,
        migrate: None,
        confirm: None,
        operator_proof: None,
        without_restore_point: false,
    };
    let org = plan.app.org.clone();
    // Judged before the members it creates existed, which it counts as joining.
    let classes = if plan.adds.is_empty() {
        BTreeMap::new()
    } else {
        BTreeMap::from([(plan.app.app_id.clone(), class)])
    };
    let mut apps = vec![plan.app];
    apps.extend(plan.members);
    start_run_with(node, org, run, apps, who, (plan.targets, classes)).await
}

/// What a unit's upgrade consent states (`__upgrade_unit`): the instance, its release, each
/// moving member's target and each member it adds.
fn unit_consent_args(plan: &UnitPlan) -> Value {
    json!({
        "app": plan.app.app_id, "package": plan.target.package,
        "version": plan.target.version, "targets": plan.targets, "adds": adds_json(&plan.adds),
    })
}

/// The members an upgrade creates, as its consent states them: by name, package and version.
fn adds_json(adds: &BTreeMap<String, (String, String)>) -> Value {
    adds.iter()
        .map(|(name, (package, version))| {
            (
                name.clone(),
                json!({ "package": package, "version": version }),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// A unit's run, judged once as a whole under its instance's policy, as its `UpgradeApp`s
/// apply ([`crate::system::SystemState::run_update_gate`]): the unit's class (its members
/// moving to `plan`'s targets), and where the instance's policy asks for a second
/// approver and the unit is not green, another owner's or admin's first approval of this
/// very unit (`upgrade-approvals` with `unit`). Asked before the passkey, by the route
/// and the consent page alike.
pub(crate) async fn unit_gate(
    node: &Node,
    plan: &UnitPlan,
    account: &str,
) -> Result<Option<crate::types::UpgradeClass>, ApiError> {
    // Every part at once: a member refused after its instance moved would split the unit.
    node.sys(|s| {
        s.within_lineage(&plan.app, Some(&plan.target))?;
        plan.members.iter().try_for_each(|m| {
            let Some(t) = plan.targets.get(&m.app_id) else {
                return Ok(());
            };
            let to = PackageRef {
                package: t.package.clone(),
                version: t.version.clone(),
                service: None,
                compute: false,
            };
            s.within_lineage(m, Some(&to))
        })
    })
    .map_err(crate::node::rejected)?;
    let class = class_of(node, &plan.app.app_id, Some(&plan.target), (true, true)).await;
    let now = command_time(node);
    node.sys(|s| {
        s.update_gate(
            &plan.app,
            Some(&plan.target),
            class.as_ref(),
            &plan.targets,
            account,
            now,
        )
    })
    .map_err(crate::node::rejected)?;
    Ok(class)
}

/// A unit member is not moved on its own off the range the instance that created it
/// references it with (`uses` in the release the instance runs): `409
/// OUTSIDE_UNIT_RANGE`. Moving the whole unit is [`app_upgrade_unit`]'s.
async fn refuse_off_unit_range(
    node: &Node,
    app: &crate::types::AppRecord,
    to: Option<&crate::system::PackageRef>,
) -> Result<(), ApiError> {
    let Some(to) = to else {
        return Ok(());
    };
    let owner = node.sys(|s| {
        let root = s.apps.records.get(s.unit_parent(&app.app_id)?)?;
        let (name, _) = root.links.iter().find(|(_, m)| **m == app.app_id)?;
        Some((root.clone(), name.clone()))
    });
    let Some((root, name)) = owner else {
        return Ok(());
    };
    let Some(release) = node.release_of_app(&root) else {
        return Ok(());
    };
    let Some(version) = node.sys(|s| {
        s.packages
            .records
            .get(&release.at.package)
            .and_then(|p| p.versions.get(&release.at.version))
            .cloned()
    }) else {
        return Ok(());
    };
    let card = crate::consent_page::release_capabilities(
        node,
        &release.at.package,
        &version,
        release.at.service.as_deref(),
    )
    .await?;
    let Ok(u) = serde_json::from_value::<calimero_bundle::BundleUse>(card["uses"][&name].clone())
    else {
        return Ok(());
    };
    let inside = semver::VersionReq::parse(&u.range)
        .is_ok_and(|range| semver::Version::parse(&to.version).is_ok_and(|v| range.matches(&v)));
    if u.package != to.package || !inside {
        return Err(ApiError::new(
            409,
            "OUTSIDE_UNIT_RANGE",
            &format!(
                "{} is {}'s {name}, which takes {} {}: upgrade the unit with /apps/{}/upgrade-unit",
                app.app_id, root.app_id, u.package, u.range, root.app_id
            ),
        ));
    }
    Ok(())
}

/// `GET /apps/{app}/update`: whether a newer release is there for the instance to
/// move to, and whether the caller may approve the move. For whoever may read the app's
/// own record (`GET /apps/{app}`'s rule, a session bound to its package included), so
/// its frontend can say "an update is available" and open the consent page.
///
/// `available`: for an instance from a deployment, the release its deployment offers
/// for the package it runs (the newest, when it offers several) where that is not the
/// one it runs (`source: deployment`); for any other, the newest release of its package
/// the caller sees (a session bound to the package sees them all) that is newer than
/// the one it runs and that the upgrade would take (`report::newest_reachable`:
/// authority and runtime; `source: release`). `mayApprove`: whether the caller may
/// approve it ([`upgrade_refusal`]). `approvers`: `operator` where the cluster gives it
/// app upgrades, else `owner-and-admins` (the owner and admins of the app's
/// organization).
async fn app_update(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let (app, p) = readable_app(&node, &headers, &app_id).await?;
    let account = p.as_ref().and_then(|p| p.caller.account());
    let bound = p.as_ref().and_then(Principal::bound_app);
    Ok(Json(update_view(&node, &app, account, bound).await))
}

/// `GET /apps/{app}/update`'s answer for `app`, read by `account` (through package
/// `bound`'s frontend, `SystemState::sees_release_from`); `GET /orgs/{org}/updates` lists the same.
pub(crate) async fn update_view(
    node: &Node,
    app: &crate::types::AppRecord,
    account: Option<&str>,
    bound: Option<&str>,
) -> Value {
    let app = app.clone();
    // The release it runs, named by its record even once uninstalled while another ships
    // its WASM: its update is then shown, unclassified. A record naming none is told only a
    // release its reader reads.
    let running = match &app.release {
        Some(r) => node
            .release_of_app(&app)
            .map(|r| r.at)
            .or_else(|| Some(r.clone())),
        None => node.sys(|s| {
            let reader = crate::report::Reader::Account(account.unwrap_or_default());
            crate::report::release_of_bundle(s, &app.bundle, reader).map(|r| {
                crate::system::PackageRef {
                    package: r.package,
                    version: r.version,
                    service: r.service,
                    compute: false,
                }
            })
        }),
    };
    let runtimes = node.runtimes(&app.replicas).await;
    let by_operator =
        node.sys(|s| s.governance().app_upgrades == crate::system::Authority::Operator);
    let serve = app
        .deployment
        .as_ref()
        .map(|d| node.deployment_serve_view(d))
        .unwrap_or_default();
    let available = node.sys(|s| {
        let r = running.as_ref()?;
        if let Some(d) = &app.deployment {
            let d = s.deployments.records.get(d)?;
            let offered = d
                .apps
                .values()
                .filter(|o| {
                    o.package == r.package
                        && s.offered_release(o)
                            .is_some_and(|v| s.offer_serves_with(d, v, &serve))
                })
                .map(|o| o.version.as_str())
                .max_by(|a, b| crate::system::compare_versions(a, b))?;
            return (offered != r.version).then(
                || json!({ "package": r.package, "version": offered, "source": "deployment" }),
            );
        }
        let current = crate::report::ReleaseName {
            package: r.package.clone(),
            version: r.version.clone(),
            service: r.service.clone(),
        };
        let frontend = bound == Some(r.package.as_str());
        let sees = |v: &crate::system::PackageVersion| {
            account.is_some_and(|a| s.sees_release_from(v, a, frontend))
                || s.sees_release(v, crate::system::OPERATOR)
        };
        let newer = crate::report::newer_versions(s, &current, sees);
        let v = crate::report::newest_reachable(s, &app, &current, &newer, &runtimes)?;
        Some(json!({ "package": r.package, "version": v.version, "source": "release" }))
    });
    let may_approve =
        !by_operator && account.is_some_and(|a| upgrade_refusal(node, &app, a).is_none());
    let approvers = if by_operator {
        "operator"
    } else {
        "owner-and-admins"
    };
    // The classifier's verdict on the available update: over the whole unit when the
    // instance has members (they move with it, `upgrade-unit`), else the app alone.
    let mut available = available;
    if let Some(a) = available.as_mut() {
        let version = a["version"].as_str().unwrap_or_default().to_owned();
        let whole_unit = !app.links.is_empty()
            && member_targets_readable(node, &app, running.as_ref(), &version, account).await;
        let package = running
            .as_ref()
            .map(|r| r.package.clone())
            .unwrap_or_default();
        match crate::egress::judged_update(node, &app, (&package, &version), (whole_unit, true))
            .await
        {
            Ok(Some(c)) => {
                let summary = crate::consent_page::update_summary(&c);
                // Unclassified: what compares the two sides is unknown (`null`), not unchanged.
                if let (Some(o), Value::Object(c)) =
                    (a.as_object_mut(), crate::egress::verdict_json(&c))
                {
                    o.extend(c);
                    let _prev = o.insert("summary".into(), json!(summary));
                }
            }
            Ok(None) => {}
            Err(e) => {
                warn!(app = %app.app_id, status = e.status, code = %e.code, "the available update was not classified")
            }
        }
    }
    // The policy in force, the live first approvals of this app's updates, and how many
    // approvals the available one needs: two for a red (or unclassified) one where the
    // policy asks for a second approver.
    let now = command_time(node);
    let (policy, source) = node.sys(|s| s.upgrade_policy_of(&app));
    let pending = node.sys(|s| pending_approvals(s, &app, now));
    if let Some(a) = available.as_mut() {
        let green = a["class"] == json!("green");
        a["approvalsNeeded"] = json!(if policy.second_approver && !green {
            2
        } else {
            1
        });
        let version = a["version"].as_str().unwrap_or_default().to_owned();
        let package = a["package"].as_str().unwrap_or_default().to_owned();
        let first = node.sys(|s| {
            s.orgs.records.get(&app.org).and_then(|o| {
                o.pending_upgrades
                    .iter()
                    .find(|(approved, p)| {
                        p.covers(approved, &app.app_id, &package, &version)
                            && s.approval_live(&app.org, approved, p, now)
                    })
                    .map(|(_, p)| p.by.clone())
            })
        });
        if let Some(by) = first {
            a["approvedBy"] = json!(by);
        }
    }
    json!(UpdateView {
        app: app.app_id.clone(),
        running: running.map(|r| ReleaseRef {
            package: r.package,
            version: r.version,
        }),
        available,
        unit: !app.links.is_empty(),
        may_approve,
        approvers: approvers.to_owned(),
        policy: PolicyInForce {
            auto_apply: policy.auto_apply,
            hold_hours: policy.hold_hours,
            second_approver: policy.second_approver,
            source: source.to_owned(),
        },
        pending_approvals: pending,
        deployment: app
            .deployment
            .as_ref()
            .and_then(|d| node.sys(|s| s.deployment_shown(d))),
    })
}

/// What `POST /apps/{app}/upgrade` answers: the app log's entry, how it ended, the app's error
/// (`null` when it ended `ok`) and whether the release ships a compute component.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct UpgradeApplied {
    index: u64,
    status: crate::app::Status,
    error: Value,
    compute: bool,
}

/// `GET /apps/{app}/update`: the release the instance runs, the update available to it (with
/// the classifier's verdict), who may approve it, the policy in force and the live first
/// approvals.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpdateView {
    app: String,
    running: Option<ReleaseRef>,
    available: Option<Value>,
    unit: bool,
    may_approve: bool,
    approvers: String,
    policy: PolicyInForce,
    pending_approvals: Vec<PendingApprovalView>,
    deployment: Option<Value>,
}

/// A release: its package and version.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ReleaseRef {
    package: String,
    version: String,
}

/// The update policy an instance follows, and where it comes from.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PolicyInForce {
    auto_apply: crate::types::AutoApply,
    hold_hours: u32,
    second_approver: bool,
    source: String,
}

/// A first approval of a red update waiting for its second (`#PendingApproval`).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PendingApprovalView {
    app: String,
    package: String,
    version: String,
    targets: BTreeMap<String, crate::types::RunTarget>,
    by: String,
    at: u64,
    expires_at: u64,
    class: calimero_bundle::update::Class,
    reasons: Vec<calimero_bundle::update::Reason>,
}

/// `GET /apps/{app}/egress`: where the instance's unit may send data now (`destinations`,
/// `members`), and whether its egress switch is on.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EgressView {
    #[serde(flatten)]
    unit: crate::egress::UnitEgress,
    app: String,
    egress: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    off_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
}

/// Whether `account` may be shown the releases `app`'s members move to with its update to
/// `version`: a member of its organization, or one who may use each of them. They are
/// chosen for the owner (`unit_members`), so a guest or visitor reaching the app is not.
async fn member_targets_readable(
    node: &Node,
    app: &crate::types::AppRecord,
    running: Option<&crate::system::PackageRef>,
    version: &str,
    account: Option<&str>,
) -> bool {
    let (Some(account), Some(running)) = (account, running) else {
        return false;
    };
    if node.member_of_fresh(&app.org, account) {
        return true;
    }
    let target = crate::system::PackageRef {
        version: version.to_owned(),
        ..running.clone()
    };
    let Ok(unit) =
        super::apps::unit_members(node, &target, &app.owner, app.deployment.as_deref()).await
    else {
        return false;
    };
    node.sys(|s| {
        unit.members
            .values()
            .all(|(package, version)| s.release_used(package, version, account).is_some())
    })
}

/// The live first approvals ([`crate::system::SystemState::approval_live`]) that cover
/// `app` at `now`: of the app itself, or of the unit it is a member of, each with the app
/// approved, its targets, approver, time, expiry and the class its approver was shown.
pub(super) fn pending_approvals(
    s: &SystemState,
    app: &crate::types::AppRecord,
    now: u64,
) -> Vec<PendingApprovalView> {
    let Some(o) = s.orgs.records.get(&app.org) else {
        return Vec::new();
    };
    o.pending_upgrades
        .iter()
        .filter(|(approved, p)| {
            (**approved == app.app_id || p.targets.contains_key(&app.app_id))
                && s.approval_live(&app.org, approved, p, now)
        })
        .map(|(approved, p)| approval_json(approved, p))
        .collect()
}

/// A first approval `p` of `approved` as the API answers it (the `PendingApproval`
/// schema): `pendingApprovals` lists these, and `POST /apps/{app}/upgrade-approvals`
/// answers the one it logged.
pub(super) fn approval_json(
    approved: &str,
    p: &crate::types::PendingApproval,
) -> PendingApprovalView {
    PendingApprovalView {
        app: approved.to_owned(),
        package: p.package.clone(),
        version: p.version.clone(),
        targets: p.targets.clone(),
        by: p.by.clone(),
        at: p.at,
        expires_at: p.at.saturating_add(crate::types::MAX_APPROVAL_AGE_SECS),
        class: p.class.class,
        reasons: p.class.reasons.clone(),
    }
}

/// The app `app_id` for whoever `GET /apps/{app}` admits (`principal`, `within`,
/// `reaches`; an anonymous caller judged on fresh state), with the caller; `404` for
/// anyone else.
pub(super) async fn readable_app(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
) -> Result<(crate::types::AppRecord, Option<Principal>), ApiError> {
    // Under the read-index lease, and again on rounds of its own when it refuses
    // ([`Node::leased`]), as `GET /apps/{app}`.
    node.leased(|| readable_app_once(node, headers, app_id))
        .await
}

/// [`readable_app`], judged once on the rounds the current lease allows.
async fn readable_app_once(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
) -> Result<(crate::types::AppRecord, Option<Principal>), ApiError> {
    let app_id = node.canonical_app_id(app_id);
    let p = principal(node, headers).await?;
    // As of a round of its organization's tenant group, the record read after it.
    let sys_index = p.as_ref().and_then(|p| p.sys_index);
    let (app, fresh) = node.fresh_app(&app_id, sys_index).await?;
    if let Some(p) = &p {
        crate::node::require_caught_up(fresh)?;
        p.within(node, &app)?;
    }
    require_reached(node, &app, p.as_ref())?;
    Ok((app, p))
}

/// `GET /apps/{app}/egress`: where the instance's unit may send data now, for whoever
/// `GET /apps/{app}` admits. `destinations` is every destination of the app and its
/// members (`links`, transitively; never an attached app), empty when no data leaves
/// Calimero (an external endpoint, a TEE included, is listed like any other), and
/// `members` each member by path with its app, release and own destinations. A
/// development bundle declares none: `destinations: []`.
async fn app_egress(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<EgressView>> {
    let (app, _p) = readable_app(&node, &headers, &app_id).await?;
    let placed = crate::egress::instance_unit(&node, &app).await?;
    let described = placed
        .as_ref()
        .map_or_else(crate::egress::UnitEgress::default, crate::egress::describe);
    // The egress switch, over the destinations: off, none of them is reached.
    let off = node.sys(|s| s.egress_off(&app));
    let page = node
        .release_of_app(&app)
        .map(|r| r.version.frontend_connect)
        .unwrap_or_default();
    Ok(Json(EgressView {
        unit: described,
        app: app.app_id.clone(),
        egress: if off.is_some() { "off" } else { "on" }.to_owned(),
        off_by: off.map(|by| by.wire().to_owned()),
        summary: off.map(|_| crate::egress::no_egress(&page)),
    }))
}

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps/{app}/upgrade", post(app_upgrade))
        .route("/apps/{app}/update", get(app_update))
        .route("/apps/{app}/egress", get(app_egress).post(app_set_egress))
        .route("/apps/{app}/upgrade-unit", post(app_upgrade_unit))
        .route("/orgs/{org}/upgrade", post(org_upgrade))
        .route("/orgs/{org}/upgrades/{run}", get(org_upgrade_status))
        .route("/orgs/{org}/upgrades/{run}/retry", post(org_upgrade_retry))
        .route(
            "/orgs/{org}/packages/{package}/upgrade",
            post(publisher_upgrade),
        )
        .route("/ops/apps/{app}/upgrade", post(ops_upgrade))
        .route("/ops/orgs/{org}/upgrade", post(ops_org_upgrade))
        .route(
            "/ops/orgs/{org}/upgrades/{run}",
            get(ops_org_upgrade_status),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_follows_an_instance_on_the_runs_release_and_waits_until_its_end_is_noted() {
        let unit = crate::types::UnitMove {
            instance: "i".into(),
            package: "p".into(),
            version: "2.0.0".into(),
        };
        let at = |package: &str, version: &str| -> PackageRef {
            serde_json::from_value(json!({ "package": package, "version": version })).unwrap()
        };
        let why = |runs: Option<&PackageRef>, noted| {
            instance_not_moved(&unit, runs, noted).map(|e| (e.status, e.code))
        };
        let stays = Some((409, "INSTANCE_NOT_MOVED".to_owned()));
        for noted in [false, true] {
            assert_eq!(why(Some(&at("p", "2.0.0")), noted), None);
        }
        for runs in [Some(at("p", "1.0.0")), Some(at("q", "2.0.0")), None] {
            assert_eq!(why(runs.as_ref(), true), stays, "{runs:?}");
            assert_eq!(why(runs.as_ref(), false).unwrap().0, BEHIND, "{runs:?}");
        }
    }

    #[test]
    fn a_record_takes_only_the_restore_point_of_its_own_group_and_code() {
        let app = json!({
            "appId": "a", "name": "a", "group": 9, "bundle": "b1", "computeBundle": "c1",
            "owner": "o", "org": "g", "replicas": [1], "createdAt": 0,
        });
        let app: crate::types::AppRecord = serde_json::from_value(app).unwrap();
        let named = |bundle: &str, compute: Option<&str>, group: u64| {
            let source = json!({ "name": "n", "sha256": "s", "index": 3 });
            let point = json!({ "node": 1, "group": group, "source": source });
            let switched = json!({
                "bundle": bundle, "computeBundle": compute, "restorePoint": point, "tsMs": 1,
            });
            switch_of_record(&app, &switched).is_some()
        };
        assert!(named("b1", Some("c1"), 9));
        assert!(!named("b0", Some("c1"), 9), "it left other code");
        assert!(!named("b1", None, 9), "it left another compute component");
        assert!(!named("b1", Some("c1"), 8), "taken of the group before");
        assert!(switch_of_record(&app, &Value::Null).is_none());
    }

    #[test]
    fn a_run_comes_back_ever_later_and_gives_up() {
        let mut at = Duration::ZERO;
        let mut waits = Vec::new();
        for tries in 0.. {
            let Some(wait) = run_retry_after(tries, at, RUN_RETRY_FOR) else {
                break;
            };
            waits.push(wait);
            at += wait;
        }
        assert_eq!(waits[0], Duration::from_millis(500));
        assert!(waits.windows(2).all(|w| w[0] <= w[1]));
        assert!(waits.iter().all(|w| *w <= MAX_RUN_WAIT));
        assert!(at < RUN_RETRY_FOR + MAX_RUN_WAIT, "{at:?}");
        // Slow passes count toward the same deadline as the waits between them.
        assert_eq!(run_retry_after(1, RUN_RETRY_FOR, RUN_RETRY_FOR), None);
    }
}
