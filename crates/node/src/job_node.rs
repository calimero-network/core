//! A job node (`merod run --job-node`): runs compute for a cluster's apps and
//! holds none of its keys, store, Raft or system group; serves only `/health`, `/attestation` and `/job/*`.

mod admission;
mod bundles;
mod exec;
mod runs;
mod scratch;

use std::net::SocketAddr;
use std::path::PathBuf;
#[cfg(feature = "testing")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_sealed::{expire_sessions, intercept, SealedOptions, SealedTransport};
use serde::Deserialize;
use serde_json::{json, to_value, Value};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::attest::{
    job_key_binding, job_scratch_binding, AttestationDoc, KmsKeys, Mode, Quoter, Release,
    JOB_SCRATCH_DISK, JOB_SCRATCH_MEMORY, JOB_SCRATCH_SEALED,
};
use crate::error::ApiError;
use crate::job_wire::LOAD_SIGNATURE_HEADER;
use crate::node::attested_release;

pub const RUNS_PER_JOB_NODE: usize = 2; // How many compute runs one job node takes at once

const SCRATCH_DIR: &str = "scratch"; // Where run files live under the data directory

const STOP_WAIT: Duration = Duration::from_secs(2); // How long [`RunningJob::stop`] waits for the server to drain

const SWEEP_EVERY: Duration = Duration::from_secs(1); // How often finished and abandoned runs are looked for

pub use runs::{
    CANCEL_WAIT, MAX_ASSIGNMENT_BYTES, MAX_PIPELINE_RUN_INPUTS, NEED_BUNDLE, TOKEN_HEADER,
    UNKNOWN_RUN,
};

/// What a job node is started with: nothing of a cluster's storage or keys.
#[derive(Clone, Debug)]
pub struct JobConfig {
    pub node_id: u64,
    pub listen: SocketAddr,
    /// Run files live under its `scratch` directory.
    pub data_dir: PathBuf,
    pub cluster: String,
    pub attestation: Mode,
    pub sealed_required: bool,
    /// Refuse the classic sealed handshakes (`--post-quantum-only`): only
    /// hybrid sessions open.
    pub post_quantum_only: bool,
    pub release: String,
    pub tee_release: Option<String>,
    pub tee_profile: Option<String>,
    /// The cluster's identity key (`GET /ops/cluster`): work and components it did not sign are refused.
    pub cluster_identity: [u8; 32],
    /// The cluster identity's hybrid key (`GET /ops/cluster`'s `identityHybrid`), when the node
    /// was started with it: its Ed25519 half is `cluster_identity`, and an assignment or a
    /// component without both halves' signature is refused
    /// ([The job node](https://calimero-network.github.io/core/protocol/compute-actions/#the-job-node)).
    pub cluster_identity_hybrid: Option<calimero_identity::hybrid::HybridPublicKey>,
    /// How many compute runs this node takes at once.
    pub slots: usize,
    /// The record of the mero-kms key of the data disk `data_dir` is on (`--kms-disk-evidence`,
    /// `merod kms disk-key --evidence-out`): the jobs quote binds it, and a leader sends no work
    /// to a job node that keeps its runs' files in the clear on a disk no such key encrypts
    /// ([The job node](https://calimero-network.github.io/core/protocol/compute-actions/#the-job-node)).
    pub disk: Option<calimero_tee_attestation::KmsEvidence>,
    /// Whether, without `disk` and outside memory, the node seals its runs' files under a key it
    /// holds only in memory (`scratch: "sealed"`). On in every node `merod` starts; a test turns
    /// it off to stand for a job node that keeps them in the clear, which a leader refuses.
    pub seal_scratch: bool,
}

impl JobConfig {
    fn attested_release(&self) -> Release {
        attested_release(
            &self.release,
            self.tee_release.as_deref(),
            self.tee_profile.as_deref(),
            self.attestation,
        )
    }
}

struct JobNode {
    config: JobConfig,
    transport: Arc<SealedTransport>,
    /// Signs the reports of this node's runs. Made in memory at start, never stored.
    job_key: ed25519_dalek::SigningKey,
    /// Compiles and runs compute only; holds no key.
    engine: Arc<WasmtimeEngine>,
    bundles: bundles::Bundles,
    runs: runs::Runs,
    scratch: PathBuf,
    /// Whether `scratch` is on tmpfs or ramfs: the runs' files are then in the TD's memory.
    scratch_in_memory: bool,
    /// How the runs' files lie in `scratch`: sealed under a key in memory where neither a
    /// mero-kms disk nor memory keeps them from the host.
    slots: scratch::Scratch,
    dirs: AtomicU64,
    /// Makes this node's quotes, off the async workers and one at a time.
    quoter: Quoter,
    /// While set, every run answers `running`, as a stuck node would (feature `testing`).
    #[cfg(feature = "testing")]
    stuck: AtomicBool,
    /// While set, run status, cancel and load never answer, as a frozen node (feature `testing`).
    #[cfg(feature = "testing")]
    frozen: AtomicBool,
    /// While set, every output route answers an error (feature `testing`).
    #[cfg(feature = "testing")]
    outputs_fail: AtomicBool,
    /// While set, a report names a log, as no job node of this release does (feature `testing`).
    #[cfg(feature = "testing")]
    log_named: AtomicBool,
    /// Milliseconds every output route waits before it answers (feature `testing`).
    #[cfg(feature = "testing")]
    outputs_delay_ms: AtomicU64,
    /// How many output requests still fail after `outputs_slow` (feature `testing`).
    #[cfg(feature = "testing")]
    outputs_failing: std::sync::atomic::AtomicU32,
    /// How long a failing output request waits before it answers an error (feature `testing`).
    #[cfg(feature = "testing")]
    outputs_slow: AtomicU64,
    /// Output segment answers left before one fails once; `usize::MAX` for never (feature `testing`).
    #[cfg(feature = "testing")]
    output_cut: std::sync::atomic::AtomicUsize,
    /// While set, the next input finish fails once (feature `testing`).
    #[cfg(feature = "testing")]
    finish_input_fails: AtomicBool,
    /// The output segments answered, as (output, segment), and the longest answer (feature `testing`).
    #[cfg(feature = "testing")]
    output_log: Mutex<(Vec<(usize, usize)>, usize)>,
    /// The load signature each load request carried, `None` for none (feature `testing`).
    #[cfg(feature = "testing")]
    load_signatures: Mutex<Vec<Option<String>>>,
    /// The usage of each run's report this node signed, by run and attempt (feature `testing`).
    #[cfg(feature = "testing")]
    signed_usage: Mutex<std::collections::BTreeMap<(String, u32), crate::job_wire::ReportUsage>>,
}

impl JobNode {
    /// A directory name no other run of this process has.
    fn next_dir(&self) -> u64 {
        self.dirs.fetch_add(1, Ordering::Relaxed)
    }
}

/// `m`'s contents; a thread that panicked holding it leaves them usable.
fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running job node.
pub struct RunningJob {
    pub addr: SocketAddr,
    /// The job signing key's public half, as `purpose=jobs` attests it.
    pub job_key: [u8; 32],
    job: Arc<JobNode>,
    shutdown: CancellationToken,
    server: tokio::task::JoinHandle<()>,
}

impl RunningJob {
    /// Stop serving, and stop the runs.
    pub async fn stop(self) {
        self.job.runs.cancel_all();
        self.shutdown.cancel();
        let mut server = self.server;
        if tokio::time::timeout(STOP_WAIT, &mut server).await.is_err() {
            server.abort();
        }
    }

    /// Makes every run's status and cancel answer `running` from now on. Tests only.
    #[cfg(feature = "testing")]
    pub fn answer_running_always(&self) {
        self.job.stuck.store(true, Ordering::Relaxed);
    }

    /// Makes run status, cancel and load requests hang from now on. Tests only.
    #[cfg(feature = "testing")]
    pub fn freeze(&self) {
        self.job.frozen.store(true, Ordering::Relaxed);
    }

    /// Makes every output and key route answer an error from now on. Tests only.
    #[cfg(feature = "testing")]
    pub fn fail_outputs(&self) {
        self.job.outputs_fail.store(true, Ordering::Relaxed);
    }

    /// Makes every report name a log from now on, signed: what a leader must refuse. Tests only.
    #[cfg(feature = "testing")]
    pub fn name_logs(&self) {
        self.job.log_named.store(true, Ordering::Relaxed);
    }

    /// Makes every output route wait `delay` before it answers, as a slow link would. Tests only.
    #[cfg(feature = "testing")]
    pub fn delay_outputs(&self, delay: std::time::Duration) {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.job.outputs_delay_ms.store(ms, Ordering::Relaxed);
    }

    /// Makes the next `times` output requests wait `delay` and then answer an error. Tests only.
    #[cfg(feature = "testing")]
    pub fn fail_outputs_slowly(&self, delay: std::time::Duration, times: u32) {
        let ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self.job.outputs_slow.store(ms, Ordering::Relaxed);
        self.job.outputs_failing.store(times, Ordering::Relaxed);
    }

    /// Makes one output segment request fail after `answers` more answers. Tests only.
    #[cfg(feature = "testing")]
    pub fn cut_outputs_after(&self, answers: usize) {
        self.job.output_cut.store(answers, Ordering::Relaxed);
    }

    /// Makes the next input a run finishes fail once, as a disk fault would. Tests only.
    #[cfg(feature = "testing")]
    pub fn fail_next_input_finish(&self) {
        self.job.finish_input_fails.store(true, Ordering::Relaxed);
    }

    /// The output segments answered so far, as (output, segment). Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn served_output_segments(&self) -> Vec<(usize, usize)> {
        locked(&self.job.output_log).0.clone()
    }

    /// The load signature each load request carried so far. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn load_signatures_seen(&self) -> Vec<Option<String>> {
        locked(&self.job.load_signatures).clone()
    }

    /// The most bytes one output answer held. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn largest_output_answer(&self) -> usize {
        locked(&self.job.output_log).1
    }

    /// The usage this node signed in the report of each attempt of `run` it ran. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn signed_usage(&self, run: &str) -> Vec<(u32, crate::job_wire::ReportUsage)> {
        locked(&self.job.signed_usage)
            .iter()
            .filter(|((r, _), _)| r == run)
            .map(|((_, attempt), usage)| (*attempt, *usage))
            .collect()
    }

    /// The hashes of the components this node holds. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn held_bundles(&self) -> Vec<String> {
        self.job.bundles.hashes()
    }

    /// Signs `report` as this node's job key would for the assignment with `digest`. Tests only.
    #[cfg(feature = "testing")]
    pub fn sign_report(
        &self,
        digest: &[u8; 32],
        report: &crate::job_wire::Report,
    ) -> eyre::Result<String> {
        crate::job_wire::sign_report(&self.job.job_key, digest, report)
    }
}

/// Refuses a cluster identity that is not a curve point, or is one of small order: a signature
/// by such a key can be made without holding it.
fn check_cluster_identity(identity: &[u8; 32]) -> eyre::Result<()> {
    let key = ed25519_dalek::VerifyingKey::from_bytes(identity)
        .map_err(|_| eyre::eyre!("the cluster identity is not a point of the curve"))?;
    if key.is_weak() {
        eyre::bail!("the cluster identity is a weak key");
    }
    Ok(())
}

/// Start a job node and serve until stopped.
pub async fn run_job(config: JobConfig) -> eyre::Result<RunningJob> {
    check_cluster_identity(&config.cluster_identity)?;
    if let Some(hybrid) = &config.cluster_identity_hybrid {
        if hybrid.ed25519() != config.cluster_identity {
            eyre::bail!("the cluster identity's hybrid key is not that of its Ed25519 key");
        }
    }
    let scratch = config.data_dir.join(SCRATCH_DIR);
    // A restarted node knows no runs: what an earlier process left is no one's.
    if scratch.exists() {
        std::fs::remove_dir_all(&scratch)?;
    }
    std::fs::create_dir_all(&scratch)?;
    let scratch_in_memory = calimero_kms_client::disk_key::is_on_ram_filesystem(&scratch);
    let slots = if config.disk.is_none() && !scratch_in_memory && config.seal_scratch {
        scratch::Scratch::sealed(scratch::ScratchKey::generate()?)
    } else {
        scratch::Scratch::default()
    };
    let listener = TcpListener::bind(config.listen).await?;
    let addr = listener.local_addr()?;
    let transport = Arc::new(SealedTransport::generate(&SealedOptions {
        required: config.sealed_required,
        unsealed_paths: vec!["/attestation".into(), "/health".into()],
        handshakes_per_second: None,
        post_quantum_only: config.post_quantum_only,
    }));
    let job_key = ed25519_dalek::SigningKey::from_bytes(&calimero_identity::random::<32>());
    let public = job_key.verifying_key().to_bytes();
    let node_id = config.node_id;
    let quoter = Quoter::new(config.attestation);
    let job = Arc::new(JobNode {
        config,
        transport: Arc::clone(&transport),
        job_key,
        engine: Arc::new(WasmtimeEngine::for_compute()?),
        bundles: bundles::Bundles::new(),
        runs: runs::Runs::default(),
        scratch,
        scratch_in_memory,
        slots,
        dirs: AtomicU64::new(0),
        quoter,
        #[cfg(feature = "testing")]
        stuck: AtomicBool::new(false),
        #[cfg(feature = "testing")]
        frozen: AtomicBool::new(false),
        #[cfg(feature = "testing")]
        outputs_fail: AtomicBool::new(false),
        #[cfg(feature = "testing")]
        log_named: AtomicBool::new(false),
        #[cfg(feature = "testing")]
        outputs_delay_ms: AtomicU64::new(0),
        #[cfg(feature = "testing")]
        outputs_failing: std::sync::atomic::AtomicU32::new(0),
        #[cfg(feature = "testing")]
        outputs_slow: AtomicU64::new(0),
        #[cfg(feature = "testing")]
        output_cut: std::sync::atomic::AtomicUsize::new(usize::MAX),
        #[cfg(feature = "testing")]
        finish_input_fails: AtomicBool::new(false),
        #[cfg(feature = "testing")]
        output_log: Mutex::default(),
        #[cfg(feature = "testing")]
        load_signatures: Mutex::default(),
        #[cfg(feature = "testing")]
        signed_usage: Mutex::default(),
    });
    let router = Router::new()
        .route("/health", get(health))
        .route("/attestation", get(attestation))
        .route("/job/load", get(load))
        .route("/job/bundles/{hash}", put(bundles::put_bundle))
        .route(
            "/job/runs",
            post(runs::assign).layer(DefaultBodyLimit::max(runs::MAX_ASSIGNMENT_BYTES)),
        )
        .route(
            "/job/runs/{app}/{run}/{attempt}",
            get(runs::status).delete(runs::cancel),
        )
        .route(
            "/job/runs/{app}/{run}/{attempt}/inputs/{i}/{k}",
            put(runs::put_segment),
        )
        .route(
            "/job/runs/{app}/{run}/{attempt}/outputs/{i}/{k}",
            get(runs::output_segment),
        )
        // Deprecated: a run keeps no log, so both answer `404 NO_LOG` (`api-deprecations.toml`).
        .route(
            "/job/runs/{app}/{run}/{attempt}/log/{k}",
            get(runs::no_log),
        )
        .route("/job/runs/{app}/{run}/{attempt}/log/key", get(runs::no_log))
        // Components and inputs exceed axum's 2 MiB default; the sealed envelope caps requests.
        .layer(DefaultBodyLimit::max(
            calimero_sealed::server::MAX_SEALED_BYTES,
        ))
        .with_state(Arc::clone(&job));
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&transport), intercept),
        router,
    );
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let server = tokio::spawn(async move {
        let svc = axum::ServiceExt::<axum::extract::Request>::into_make_service(app);
        if let Err(e) = axum::serve(listener, svc)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await
        {
            warn!(error = %e, "job node server stopped");
        }
    });
    drop(tokio::spawn(expire_sessions(
        Arc::downgrade(&transport),
        shutdown.clone(),
    )));
    drop(tokio::spawn(sweep_runs(Arc::clone(&job), shutdown.clone())));
    info!(node = node_id, %addr, "merod serving as a job node");
    Ok(RunningJob {
        addr,
        job_key: public,
        job,
        shutdown,
        server,
    })
}

/// Drops runs whose time is up, and their files.
async fn sweep_runs(job: Arc<JobNode>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(SWEEP_EVERY) => {}
        }
        for run in job.runs.sweep(Instant::now()) {
            if let Err(e) = tokio::fs::remove_dir_all(&run.dir).await {
                warn!(path = %run.dir.display(), error = %e, "cannot remove a run's directory");
            }
        }
    }
}

async fn health(State(job): State<Arc<JobNode>>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "node": job.config.node_id,
        "role": "job",
        "release": job.config.release,
    }))
}

impl JobNode {
    /// Where this node keeps its runs' files, as its jobs quote binds it: on the data disk whose
    /// mero-kms key it was started with the record of, in memory, or (a development node) on a
    /// disk nothing says is encrypted.
    fn scratch_kind(&self) -> (Option<&'static str>, Option<KmsKeys>) {
        match &self.config.disk {
            Some(evidence) => (
                Some(JOB_SCRATCH_DISK),
                Some(KmsKeys {
                    storage: None,
                    disk: Some(evidence.clone()),
                }),
            ),
            None if self.scratch_in_memory => (Some(JOB_SCRATCH_MEMORY), None),
            None if self.slots.is_sealed() => (Some(JOB_SCRATCH_SEALED), None),
            None => (None, None),
        }
    }
}

#[derive(Deserialize)]
struct AttestQuery {
    nonce: String,
    /// Must be `jobs`.
    purpose: Option<String>,
}

async fn attestation(
    State(job): State<Arc<JobNode>>,
    Query(q): Query<AttestQuery>,
) -> Result<Json<Value>, ApiError> {
    let nonce: [u8; 32] = hex::decode(&q.nonce)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| ApiError::bad_request("BAD_NONCE", "nonce must be 32 bytes hex"))?;
    // A quote for the transport key alone would open every channel that
    // attests it the usual way (key delivery, peer posts) to this node.
    if q.purpose.as_deref() != Some("jobs") {
        return Err(ApiError::not_found("a job node attests only its job key"));
    }
    let transport_key = job.transport.public_key();
    let job_key = job.job_key.verifying_key().to_bytes();
    let mut report = [0; 64];
    report[..32].copy_from_slice(&nonce);
    let release = job.config.attested_release();
    let binding = job_key_binding(
        &transport_key,
        &job_key,
        &release.version,
        &job.config.cluster,
        job.config.node_id,
        Some(&job.config.cluster_identity),
    );
    let (scratch, kms) = job.scratch_kind();
    report[32..].copy_from_slice(&match scratch {
        Some(kind) => job_scratch_binding(&binding, kind, kms.as_ref()),
        None => binding,
    });
    let quote = job.quoter.quote(report).await?;
    let doc = AttestationDoc {
        quote: STANDARD.encode(quote),
        transport_key: hex::encode(transport_key),
        app_hash: hex::encode([0; 32]),
        nonce: hex::encode(nonce),
        release,
        cluster: job.config.cluster.clone(),
        node: job.config.node_id,
        mock: job.config.attestation == Mode::Mock,
        receipt_key: None,
        receipt_key_hybrid: None,
        governance: None,
        kms,
        job_key: Some(hex::encode(job_key)),
        cluster_identity: Some(hex::encode(job.config.cluster_identity)),
        cluster_identity_hybrid: None,
        interval: None,
        scratch: scratch.map(str::to_owned),
    };
    Ok(Json(to_value(doc).unwrap_or_default()))
}

/// `GET /job/load`: how many runs this node has and how many it takes, to a request the
/// cluster identity signed for this node or one that carries no signature.
async fn load(
    State(job): State<Arc<JobNode>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let signature = headers
        .get(LOAD_SIGNATURE_HEADER)
        .map(|v| v.to_str().unwrap_or_default());
    #[cfg(feature = "testing")]
    locked(&job.load_signatures).push(signature.map(str::to_owned));
    admission::admit_load(&job.config, signature)?;
    #[cfg(feature = "testing")]
    if job.frozen.load(Ordering::Relaxed) {
        std::future::pending::<()>().await;
    }
    Ok(Json(json!({
        "running": job.runs.active(),
        "capacity": job.config.slots,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cluster_identity_must_be_a_strong_curve_point() {
        let real = crate::backup::cluster_identity_key(&[1; 32]);
        assert!(check_cluster_identity(&real.verifying_key().to_bytes()).is_ok());
        // The neutral element and a point of order 4 sign for anyone.
        let mut neutral = [0u8; 32];
        neutral[0] = 1;
        for weak in [neutral, [0u8; 32]] {
            let e = check_cluster_identity(&weak).unwrap_err();
            assert!(e.to_string().contains("weak"), "{e}");
        }
        let off_curve = (2u8..=255)
            .map(|y| {
                let mut b = [0u8; 32];
                b[0] = y;
                b
            })
            .find(|b| ed25519_dalek::VerifyingKey::from_bytes(b).is_err())
            .unwrap();
        let e = check_cluster_identity(&off_curve).unwrap_err();
        assert!(e.to_string().contains("not a point"), "{e}");
    }
}
