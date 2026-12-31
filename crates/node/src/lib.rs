//! The Calimero node.
//!
//! One process inside a TDX VM. It hosts the cluster's system group and the
//! app groups placed on it, runs app calls on each group's leader, and serves
//! clients only through the sealed channel bound into its attestation.
//!
//! Spec: [Protocol overview](https://calimero-network.github.io/core/protocol/overview/),
//! [Architecture](https://calimero-network.github.io/core/contribute/architecture/).
//! Crate guide: [`crates/node/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/node/AGENTS.md).

// openraft 0.10's futures nest deeper than the default limit lets rustc lay out the
// handlers that await a group's Raft core (`api::account_proof::prove`).
#![recursion_limit = "256"]
// Tests write their files however is shortest; clippy lints the crate without them too.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
use futures_util::StreamExt as _;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

pub mod account_page;
pub mod action_streams;
pub mod api;
pub mod app;
pub mod app_host;
pub mod attest;
pub mod backup;
pub mod cluster_key;
pub mod compile;
pub mod component;
pub mod connections;
pub mod consent_page;
mod egress;
pub mod error;
pub mod event_streams;
pub mod files;
pub mod idempotency;
pub mod inspect;
pub mod job_node;
pub mod job_wire;
pub mod kms;
mod last_written;
pub mod local;
pub mod log_safe;
pub mod membership;
pub mod metrics;
pub mod node;
pub mod origin_proof;
pub mod origins;
pub mod packages;
pub mod peer_tls;
pub mod placement;
pub mod presence;
pub mod recovery_disk;
pub mod report;
pub mod rollback;
pub mod runtime;
pub mod secret_use;
pub mod signing_key;
pub mod system;
#[cfg(feature = "testing")]
pub mod testing;
pub mod types;
pub mod usage;
pub mod watch;

pub use calimero_control_plane::{proof, stored};
pub use job_node::{run_job, JobConfig, RunningJob, MAX_JOB_SLOTS, RUNS_PER_JOB_NODE};
pub use node::{Config, Node};

// The control plane judges compute runs by the app host's own bounds, which it holds a copy
// of so that it does not build the host.
const _: () = assert!(
    calimero_control_plane::limits::MAX_COMPUTE_FUEL == calimero_app_host::MAX_COMPUTE_FUEL
);
const _: () =
    assert!(calimero_control_plane::limits::MAX_ACTIVE_RUNS == calimero_app_host::MAX_ACTIVE_RUNS);
// Until a node reads the quotas, its log engine goes by its own.
const _: () = {
    use calimero_control_plane::system::backup_limits as quotas;
    assert!(quotas::DEFAULT_BACKUP_LOG_BYTES_PER_APP == calimero_log::GROUP_MOST);
    assert!(quotas::DEFAULT_BACKUP_LOG_BYTES_PER_NODE == calimero_log::NODE_MOST);
};

/// The core release this build is: `[workspace.metadata.workspaces].version`
/// (`build.rs`). Not `CARGO_PKG_VERSION`, which is the workspace placeholder
/// `0.0.0` for every crate.
pub const RELEASE_VERSION: &str = env!("CALIMERO_RELEASE_VERSION");

/// How `merod --version` prints [`RELEASE_VERSION`]: its pre-release as SemVer build
/// metadata, `1.0.0+rc.45` for `1.0.0-rc.45` (`build.rs`). The same binary is promoted to
/// the plain release `1.0.0` and still names its cut. Versions are ordered and compared by
/// [`RELEASE_VERSION`], never by this.
pub const BUILD_VERSION: &str = env!("CALIMERO_BUILD_VERSION");

/// How long [`Running::stop`] waits for the node's store to close.
pub const STOP_WAIT: Duration = Duration::from_secs(10);

/// A running node.
pub struct Running {
    pub node: Arc<Node>,
    pub addr: std::net::SocketAddr,
    /// Where `--metrics-listen` serves `GET /metrics`, when configured.
    pub metrics_addr: Option<std::net::SocketAddr>,
    shutdown: CancellationToken,
    server: tokio::task::JoinHandle<()>,
}

impl Running {
    /// Hand the groups led here to other voters, stop serving and stop every group.
    /// Event streams are cut then; other open requests get two seconds to finish.
    /// Returns once the node's store is closed (or after [`STOP_WAIT`]): a
    /// task still running then (a reconcile pass, a peer post, a group's Raft
    /// task) holds the store and its lock, which `inspect` or a restart needs.
    pub async fn stop(self) {
        let began = tokio::time::Instant::now();
        self.node.hand_leads_on().await;
        let handed_on = began.elapsed();
        self.shutdown.cancel();
        let mut server = self.server;
        if tokio::time::timeout(Duration::from_secs(2), &mut server)
            .await
            .is_err()
        {
            server.abort();
        }
        let served = began.elapsed();
        self.node.engine.shutdown().await;
        self.node.groups_stopped.cancel();
        let groups_ended = began.elapsed();
        let store = self.node.engine.store_watch();
        drop(self.node);
        while store.is_open() && began.elapsed() - groups_ended < STOP_WAIT {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        info!(
            hand_over_ms = handed_on.as_millis(),
            serving_ms = (served - handed_on).as_millis(),
            groups_ms = (groups_ended - served).as_millis(),
            store_ms = (began.elapsed() - groups_ended).as_millis(),
            store_closed = !store.is_open(),
            "the node stopped"
        );
    }
}

/// An event stream ends with an error when the node stops, as on a lost connection: its reader opens
/// it again elsewhere and never takes it for finished.
async fn cut_at_stop(State(stop): State<CancellationToken>, response: Response) -> Response {
    let kind = response.headers().get(axum::http::header::CONTENT_TYPE);
    if !kind.is_some_and(|k| k.as_bytes().starts_with(b"text/event-stream")) {
        return response;
    }
    response.map(|body| {
        let open = (body.into_data_stream(), stop);
        Body::from_stream(futures_util::stream::unfold(
            open,
            |(mut body, stop)| async {
                let next = tokio::select! {
                    biased;
                    () = stop.cancelled() => Err(axum::Error::new("the node is stopping")),
                    chunk = body.next() => chunk?,
                };
                Some((next, (body, stop)))
            },
        ))
    })
}

/// The configured origins, every package's frontend origin (`app_host`)
/// and every origin a package's manager registered (`origins`), whose
/// sessions are bound to their package.
fn cors(node: &Arc<Node>) -> tower_http::cors::CorsLayer {
    use axum::http::{header, HeaderName, HeaderValue, Method};
    let origins: Vec<HeaderValue> = node
        .config
        .origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o.trim_end_matches('/')).ok())
        .collect();
    let weak = Arc::downgrade(node);
    let allow = tower_http::cors::AllowOrigin::predicate(move |origin: &HeaderValue, _| {
        origins.contains(origin)
            || (weak.upgrade().zip(origin.to_str().ok()))
                .is_some_and(|(n, o)| crate::api::app_origin(&n, o).is_some())
    });
    tower_http::cors::CorsLayer::new()
        .allow_origin(allow)
        .allow_methods([Method::GET, Method::POST, Method::DELETE])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            HeaderName::from_static(calimero_sealed::HANDSHAKE_COOKIE_HEADER),
        ])
        .expose_headers([
            header::RETRY_AFTER,
            HeaderName::from_static(calimero_sealed::HANDSHAKE_COOKIE_HEADER),
        ])
        .max_age(Duration::from_secs(600))
}

/// Start a node and serve its API until stopped.
pub async fn run(config: Config) -> eyre::Result<Running> {
    // Before any peer is judged: the peer policy reads this node's profile.
    attest::check_own_profile(
        config.attestation,
        config.tee_release.as_deref(),
        config.tee_profile.as_deref(),
    )
    .await?;
    // Before the cluster key: a founder that stops with one starts again on an empty directory.
    node::check_sys_read_lease(config.sys_read_lease, &config.raft)?;
    let listener = TcpListener::bind(config.listen).await?;
    // A new node waits here, serving only what lets a peer deliver K_c.
    let (cluster_key, listener) = cluster_key::resolve(&config, listener).await?;
    let addr = listener.local_addr()?;
    let node = Node::start(config, cluster_key).await?;
    let shutdown = node.stopping.clone();

    // The sealed envelope wraps the router from outside, so an opened request
    // is routed afresh and meets the same handlers as a direct one.
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(
            Arc::clone(&node.transport),
            calimero_sealed::intercept,
        ),
        api::router(Arc::clone(&node)).layer(axum::middleware::map_response_with_state(
            shutdown.clone(),
            cut_at_stop,
        )),
    );
    // Envelope requests timed whole, outside the envelope (`metrics::sealed`).
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&node.transport), metrics::sealed),
        app,
    );
    // Browser apps on the configured origins (the same ones passkeys are bound
    // to) may reach the node. Outermost, so a preflight is answered before the
    // sealed envelope sees it; what travels sealed needs no header of its own.
    let app = tower::Layer::layer(&cors(&node), app);
    // The consent page, in the clear on the node's own origin and outside
    // CORS: no other origin reads it or posts to it from a script.
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&node), consent_page::layer),
        app,
    );
    // The account page, like the consent page, in the clear on the node's own origin and outside CORS.
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&node), account_page::layer),
        app,
    );
    // Public views, in the clear and outside CORS: anyone reads one, a browser's `<img>`
    // included ([Public views](https://calimero-network.github.io/core/protocol/blobs/#public-views)).
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&node), api::public_views::layer),
        app,
    );
    // App frontends on their own origins, before anything of the node's.
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&node), app_host::layer),
        app,
    );
    // Outermost: on a connection past the clients' share, before anything is served to one.
    let app = tower::Layer::layer(&axum::middleware::from_fn(connections::keep_reserve), app);
    crate::metrics::mark_started();
    let server = tokio::spawn(connections::serve(
        listener,
        app,
        connections::live_shares(&node),
        connections::Waits::default(),
        shutdown.clone(),
    ));

    // Metrics for a scraper, in plain HTTP on their own address (opt-in).
    let metrics_addr = match node.config.metrics_listen {
        Some(at) => {
            let listener = TcpListener::bind(at).await?;
            let bound = listener.local_addr()?;
            let router = axum::Router::new()
                .route("/metrics", axum::routing::get(api::plain_metrics))
                .with_state(Arc::clone(&node));
            let stop = shutdown.clone();
            drop(tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, router)
                    .with_graceful_shutdown(async move { stop.cancelled().await })
                    .await
                {
                    warn!(error = %e, "metrics listener stopped");
                }
            }));
            Some(bound)
        }
        None => None,
    };

    if let Some(checkpoints) = &node.checkpoints {
        drop(tokio::spawn(Arc::clone(checkpoints).run(shutdown.clone())));
    }

    drop(tokio::spawn(calimero_sealed::expire_sessions(
        Arc::downgrade(&node.transport),
        shutdown.clone(),
    )));

    // The interval quote `/attestation?form=interval` answers with.
    drop(tokio::spawn(attest::refresh_interval_quotes(
        Arc::downgrade(&node),
        shutdown.clone(),
    )));

    // Keep hosted groups in line with the system state.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    let mut applied = node.system.subscribe_applied();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                _ = applied.changed() => {}
                () = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            // Cut short by the node's stop: a pass's system writes would each retry against the
            // stopped groups until their deadline, holding the node, and with it the store and
            // its lock, that long after the stop.
            tokio::select! {
                () = stop.cancelled() => return,
                () = node.reconcile() => {}
            }
        }
    }));

    // The read leases, apart from the pass above: it can take longer than a clock answer counts.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            let Some(node) = weak.upgrade() else { return };
            tokio::select! {
                () = stop.cancelled() => return,
                () = node.tend_read_leases() => {}
            }
            drop(node);
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }
    }));

    // Every peer's session-signing key, attested ahead of the first token it
    // issued, so a session outlives the node that issued it (failover): at
    // start, as the directory is learned, on each registration or removal.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    let mut applied = node.system.subscribe_applied();
    drop(tokio::spawn(async move {
        loop {
            let Some(node) = weak.upgrade() else { return };
            tokio::select! {
                () = stop.cancelled() => return,
                () = node.warm_issuers() => {}
            }
            drop(node);
            tokio::select! {
                () = stop.cancelled() => return,
                _ = applied.changed() => {}
                () = tokio::time::sleep(node::ISSUER_WARM_EVERY) => {}
            }
        }
    }));

    // Timer ticks of the component apps this node leads.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(node::TIMER_POLL) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            node.tick_timers();
            node.expire_uploads();
        }
    }));

    // Compute runs of the component apps this node leads.
    let weak = Arc::downgrade(&node);
    let kick = Arc::clone(&node.runs_kick);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            let poll = weak.upgrade().map_or(node::JOB_POLL, |n| n.job_poll());
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(poll) => {}
                () = kick.notified() => {}
            }
            let Some(node) = weak.upgrade() else { return };
            node.drive_runs();
        }
    }));

    // What the peers' replicas used today, for the fuel cap, every
    // `USAGE_REFRESH` while a cap is set: the cap never asks a peer during a call.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(node::USAGE_REFRESH) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            // Each body below is cut short by the stop as well, not only the wait before it, so
            // no pass holds the node past `Running::stop`.
            tokio::select! {
                () = stop.cancelled() => return,
                () = node.refresh_usage() => {}
            }
        }
    }));

    // The leader of each app group compares its replicas' state digests.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(node::digests::DIGEST_COMPARE_EVERY) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            tokio::select! {
                () = stop.cancelled() => return,
                _compared = node.compare_digests() => {}
            }
        }
    }));

    // Presence entries nobody refreshed leave.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            node.presence.sweep(crate::types::now_ms());
        }
    }));

    // What this node's runs spent with the operator's limited secrets, into the system log.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(secret_use::FLUSH_EVERY) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            tokio::select! {
                () = stop.cancelled() => return,
                () = node.flush_secret_use() => {}
            }
        }
    }));

    // State and blob bytes of the hosted apps, for `calimero_app_*_bytes`.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(usage::SAMPLE_EVERY) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            // Each scan reads an app's whole state: off the async workers.
            if let Err(e) = tokio::task::spawn_blocking(move || node.sample_usage()).await {
                warn!(error = %e, "usage sample failed");
            }
        }
    }));

    // Every node deletes the segments no app lists, then fetches the ones its apps list and it misses.
    let (weak, stop) = (Arc::downgrade(&node), shutdown.clone());
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(crate::node::SWEEP_EVERY) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            if let Err(e) = tokio::task::spawn_blocking(move || node.sweep_segments()).await {
                warn!(error = %e, "segment sweep failed");
            }
            let Some(node) = weak.upgrade() else { return };
            node.repair_segments_until(&stop).await;
        }
    }));

    // Every node fetches the segments its apps' new entries list and no push brought it.
    let (weak, stop) = (Arc::downgrade(&node), shutdown.clone());
    let newly_listed = Arc::clone(&node.newly_listed);
    drop(tokio::spawn(async move {
        loop {
            let listed = tokio::select! {
                () = stop.cancelled() => return,
                listed = newly_listed.next() => listed,
            };
            let Some(node) = weak.upgrade() else { return };
            tokio::select! {
                () = stop.cancelled() => return,
                () = node.fetch_listed(listed) => {}
            }
        }
    }));

    // Compiled components no app uses any more.
    let (weak, stop) = (Arc::downgrade(&node), shutdown.clone());
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(crate::node::COMPONENT_CACHE_SWEEP_EVERY) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            match tokio::task::spawn_blocking(move || node.sweep_component_cache()).await {
                Ok(swept) if swept.files > 0 => {
                    info!(
                        files = swept.files,
                        bytes = swept.bytes,
                        "compiled components swept"
                    );
                }
                Ok(_) => {}
                Err(e) => warn!(error = %e, "component cache sweep failed"),
            }
        }
    }));

    // Restore points no upgrade names any more, or past their undo window, and states built
    // longer ago than the operator keeps them.
    let weak = Arc::downgrade(&node);
    let stop = shutdown.clone();
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(crate::node::RESTORE_POINT_SWEEP_EVERY) => {}
            }
            let Some(node) = weak.upgrade() else { return };
            node.sweep_kept_secrets(crate::node::KEPT_SECRETS_FOR).await;
            node.sweep_restore_points().await;
            let swept = tokio::task::spawn_blocking(move || {
                node.sweep_built(std::time::SystemTime::now());
            });
            if swept.await.is_err() {
                warn!("the sweep of built states failed");
            }
        }
    }));

    // Encrypted snapshots to object storage.
    if node.config.backup_dir.is_some() {
        let weak = Arc::downgrade(&node);
        let stop = shutdown.clone();
        drop(tokio::spawn(async move {
            // From start to start, however long a pass takes: each minute has its pack.
            let every = Duration::from_secs(60);
            let mut minutes = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
            minutes.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    _ = minutes.tick() => {}
                }
                let Some(node) = weak.upgrade() else { return };
                // Each file is written to a temporary name and renamed: a pass cut by the stop
                // leaves no half-written backup.
                let backed_up = tokio::select! {
                    () = stop.cancelled() => return,
                    r = node.backup() => r,
                };
                if let Err(e) = backed_up {
                    warn!(error = %e, "backup failed");
                }
            }
        }));
    }

    // Beside the passes: one also copies files, which takes time an app that writes much has not.
    if node.config.backup_dir.is_some() {
        let weak = Arc::downgrade(&node);
        let stop = shutdown.clone();
        let fills = node.engine.log_fills();
        drop(tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = fills.notified() => {}
                }
                let Some(node) = weak.upgrade() else { return };
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = node.write_early_packs() => {}
                }
            }
        }));
    }

    // The full copies the packs of a backup pass go on from.
    if node.config.backup_dir.is_some() {
        let weak = Arc::downgrade(&node);
        let stop = shutdown.clone();
        let due = node.copies_due();
        drop(tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = due.notified() => {}
                }
                let Some(node) = weak.upgrade() else { return };
                #[cfg(feature = "testing")]
                if testing::copies_held(&node.config.data_dir) {
                    continue;
                }
                tokio::select! {
                    () = stop.cancelled() => return,
                    _failed = node.write_due_copies() => {}
                }
                tokio::select! {
                    () = stop.cancelled() => return,
                    done = node.clean_up_backups() => if let Err(e) = done {
                        let error_kind = log_safe::kind(e.as_ref());
                        warn!(%error_kind, "uploaded packs and full copies were not deleted");
                    }
                }
            }
        }));
    }

    // The recovery disk: backups sealed to each app's holder's key.
    if node.config.recovery_dir.is_some() {
        let weak = Arc::downgrade(&node);
        let stop = shutdown.clone();
        drop(tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(crate::node::recovery_disk::RECOVERY_EVERY) => {}
                }
                let Some(node) = weak.upgrade() else { return };
                // As the backup: each file is renamed into place once written.
                let written = tokio::select! {
                    () = stop.cancelled() => return,
                    r = node.write_recovery() => r,
                };
                match written {
                    Ok(pass) if pass.without_key > 0 => warn!(
                        apps = pass.without_key,
                        "apps whose holder set no backup key are not on the recovery disk"
                    ),
                    Ok(_) => {}
                    Err(e) => warn!(error = %e, "recovery disk write failed"),
                }
            }
        }));
    }

    info!(node = node.config.node_id, %addr, "merod serving");
    Ok(Running {
        node,
        addr,
        metrics_addr,
        shutdown,
        server,
    })
}
